use anchor_lang::{prelude::*, Discriminator};
use kmsg::kmsg;
use solana_program::{
    ed25519_program,
    instruction::{get_stack_height, Instruction, TRANSACTION_LEVEL_STACK_HEIGHT},
    pubkey,
    sysvar::instructions::{
        load_current_index_checked, load_instruction_at_checked, ID as SYSVAR_INSTRUCTIONS_ID,
    },
};

use crate::{
    instruction::{RefreshChainlinkPrice, RefreshPriceList, RefreshPythLazerPrice},
    oracles::{get_non_zero_price, OracleType, PriceRefreshOutcome},
    program_id::PROGRAM_ID,
    states::{OracleMappings, OraclePrices, OracleTwaps},
    utils::price_impl::check_ref_price_difference,
    ScopeError,
};

const COMPUTE_BUDGET_ID: Pubkey = pubkey!("ComputeBudget111111111111111111111111111111");
const LIGHTHOUSE_ID: Pubkey = pubkey!("L2TExMFKdjpN9kozasaurPirfHy9P8sbXoAN1qA3S95");

/// Programs whose instructions may precede a price refresh: none of them lets a user move what an
/// entry reads, or act on a price the refresh then changes. A Scope refresh that runs code its
/// mapping names allows only refreshes of its own feed after it: see
/// `check_only_same_feed_refreshes_follow`.
static ALLOWED_PRECEDING_PROGRAMS: [Pubkey; 5] = [
    COMPUTE_BUDGET_ID,
    PROGRAM_ID,
    ed25519_program::ID,
    LIGHTHOUSE_ID,
    canary_itf::ID,
];

#[derive(Accounts)]
pub struct RefreshList<'info> {
    #[account(mut, has_one = oracle_mappings)]
    pub oracle_prices: AccountLoader<'info, OraclePrices>,
    pub oracle_mappings: AccountLoader<'info, OracleMappings>,
    #[account(mut, has_one = oracle_prices, has_one = oracle_mappings)]
    pub oracle_twaps: AccountLoader<'info, OracleTwaps>,
    /// CHECK: Sysvar fixed address
    #[account(address = SYSVAR_INSTRUCTIONS_ID)]
    pub instruction_sysvar_account_info: UncheckedAccount<'info>,
    // Note: use remaining accounts as price accounts
}

/// Remove the authority before any oracle consumes remaining accounts, including in the CPI paths.
pub(super) fn refresh_accounts<'a, 'info>(
    twaps: &AccountLoader<'info, OracleTwaps>,
    accounts: &'a [AccountInfo<'info>],
) -> Result<Option<&'a [AccountInfo<'info>]>> {
    let authority = twaps.load()?.refresh_authority();
    if authority == Pubkey::default() {
        return Ok(Some(accounts));
    }
    if let Some((signer, remaining)) = accounts.split_last() {
        if signer.is_signer && signer.key == &authority {
            return Ok(Some(remaining));
        }
    }
    kmsg!("Skipping refresh: missing feed refresh signature");
    Ok(None)
}

pub fn refresh_price_list<'info>(
    ctx: Context<'info, RefreshList<'info>>,
    tokens: &[u16],
) -> Result<()> {
    let Some(price_accounts) =
        refresh_accounts(&ctx.accounts.oracle_twaps, ctx.remaining_accounts)?
    else {
        return Ok(());
    };
    let instruction_sysvar = &ctx.accounts.instruction_sysvar_account_info;
    check_execution_ctx(instruction_sysvar)?;

    let oracle_mappings = ctx.accounts.oracle_mappings.load()?;
    let mut oracle_twaps = ctx.accounts.oracle_twaps.load_mut()?;

    // No token to refresh
    if tokens.is_empty() {
        return err!(ScopeError::EmptyTokenList);
    }

    // Check that the received token list is not too long
    if tokens.len() > crate::MAX_ENTRIES {
        return Err(ProgramError::InvalidArgument.into());
    }

    // Each token needs at least one provided base account.
    // Check the received token list is at most as long as the number of provided remaining accounts
    if tokens.len() > price_accounts.len() {
        return err!(ScopeError::AccountsAndTokenMismatch);
    }

    // In case only one token is provided fail the whole transaction if the price is not valid
    let fail_tx_on_error = tokens.len() == 1;

    let zero_pk: Pubkey = Pubkey::default();

    let mut accounts_iter = price_accounts.iter();

    for &token_nb in tokens.iter() {
        let token_idx: usize = token_nb.into();
        let oracle_mapping = oracle_mappings
            .price_info_accounts
            .get(token_idx)
            .ok_or(ScopeError::BadTokenNb)?;

        let is_frozen = oracle_mappings.is_frozen(token_idx);

        let price_type: OracleType = oracle_mappings.get_entry_type(token_idx)?;
        let received_account = accounts_iter
            .next()
            .ok_or(ScopeError::AccountsAndTokenMismatch)?;
        // Ignore unset mapping accounts
        if zero_pk == *oracle_mapping {
            kmsg!("Skipping token {} as no mapping is set", token_idx);
            continue;
        }
        // Check that the provided oracle accounts are the one referenced in oracleMapping
        if *oracle_mapping != received_account.key() {
            kmsg!(
                "Invalid price account: {}, expected: {}",
                received_account.key(),
                *oracle_mapping
            );
            return err!(ScopeError::UnexpectedAccount);
        }
        if price_type.restricts_following_refreshes() {
            check_only_same_feed_refreshes_follow(
                instruction_sysvar,
                &ctx.accounts.oracle_prices.key(),
                token_idx,
                price_type,
            )?;
        }
        let clock = Clock::get()?;
        let price_res = get_non_zero_price(
            price_type,
            received_account,
            &mut accounts_iter,
            &clock,
            &oracle_twaps,
            &oracle_mappings,
            &ctx.accounts.oracle_prices,
            token_idx,
        );
        let outcome = if fail_tx_on_error {
            price_res?
        } else {
            match price_res {
                Ok(outcome) => outcome,
                Err(_) => {
                    kmsg!(
                        "Price skipped as validation failed (token {token_idx}, type {price_type:?})",
                    );
                    continue;
                }
            }
        };

        // Only temporary load as mut to allow prices to be computed based on a scope chain
        // from the price feed that is currently updated
        let mut oracle_prices = ctx.accounts.oracle_prices.load_mut()?;

        let price = match outcome {
            PriceRefreshOutcome::Suspended(generic_data) => {
                if !is_frozen {
                    oracle_prices
                        .prices
                        .get_mut(token_idx)
                        .ok_or(ScopeError::BadTokenNb)?
                        .generic_data = generic_data;
                }
                kmsg!(
                    "tk {} ({:?}) suspended, is frozen: {}",
                    token_idx,
                    price_type,
                    is_frozen
                );
                continue;
            }
            PriceRefreshOutcome::Updated(price) => price,
        };

        // Frozen entries: log the fetched price but don't update state
        if is_frozen {
            kmsg!(
                "tk {} ({:?}) is frozen, fetched price {:?} but not updating",
                token_idx,
                price_type,
                price.price.value,
            );
            continue;
        }

        if oracle_mappings.is_twap_enabled(token_idx) {
            if let Err(e) = crate::oracles::twap::update_twaps(
                &mut oracle_twaps,
                token_idx,
                &price,
                oracle_mappings.twap_enabled_bitmask[token_idx],
            ) {
                kmsg!("Error while updating TWAP of token {token_idx}: {e:?}",);
            }
        }

        // check that the price is close enough to the ref price if there is a ref price
        if oracle_mappings.ref_price[token_idx] != u16::MAX {
            let ref_price =
                oracle_prices.prices[usize::from(oracle_mappings.ref_price[token_idx])].price;

            let ref_price_tolerance_bps = oracle_mappings.get_ref_price_tolerance_bps(token_idx);
            if let Err(diff_err) =
                check_ref_price_difference(price.price, ref_price, ref_price_tolerance_bps)
            {
                // A TWAP-enabled entry skips even in a single-token refresh, where other failures
                // revert the tx: the TWAP sample recorded above must survive, as a TWAP used as
                // ref price converges only through it. With no TWAP there is nothing to preserve.
                if fail_tx_on_error && !oracle_mappings.is_twap_enabled(token_idx) {
                    return Err(diff_err);
                }
                kmsg!(
                    "Price skipped as ref price check failed (token {token_idx}, type {price_type:?})",
                );
                continue;
            }
        }
        let to_update = oracle_prices
            .prices
            .get_mut(token_idx)
            .ok_or(ScopeError::BadTokenNb)?;

        kmsg!(
            "tk {}, {:?}: {:?} to {:?} | prev_slot: {:?}, new_slot: {:?}, crt_slot: {:?}",
            token_idx,
            price_type,
            to_update.price.value,
            price.price.value,
            to_update.last_updated_slot,
            price.last_updated_slot,
            clock.slot,
        );

        *to_update = price;
    }

    Ok(())
}

/// Ensure that no user can move what an entry reads, or act on its price, before the refresh changes
/// it within the same transaction:
///
/// - Check that the refresh is not executed through a CPI.
/// - Check that every instruction preceding it comes from an allowed program.
pub(super) fn check_execution_ctx(instruction_sysvar_account_info: &AccountInfo) -> Result<()> {
    let current_index: usize = load_current_index_checked(instruction_sysvar_account_info)?.into();
    let current_ix = load_instruction_at_checked(current_index, instruction_sysvar_account_info)?;

    // the current ix must be executed by our program id. otherwise, it's a CPI.
    if PROGRAM_ID != current_ix.program_id {
        return err!(ScopeError::RefreshInCPI);
    }

    // The current stack height must be the initial one. Otherwise, it's a CPI.
    if get_stack_height() > TRANSACTION_LEVEL_STACK_HEIGHT {
        return err!(ScopeError::RefreshInCPI);
    }

    for ixn in 0..current_index {
        let ix = load_instruction_at_checked(ixn, instruction_sysvar_account_info)?;
        if !ALLOWED_PRECEDING_PROGRAMS.contains(&ix.program_id) {
            kmsg!(
                "Refresh preceded by ix {} of program {}",
                ixn,
                ix.program_id
            );
            return err!(ScopeError::RefreshWithUnexpectedIxs);
        }
    }

    Ok(())
}

/// Ensure that every price refresh following the refresh in the transaction refreshes this same
/// feed, whose prices account is `oracle_prices`, so code the refresh runs cannot move what a later
/// refresh of another feed reads, or act on a price it then changes. `token_idx` and `price_type`
/// name the entry that requires the check, for the failure log.
fn check_only_same_feed_refreshes_follow(
    instruction_sysvar_account_info: &AccountInfo,
    oracle_prices: &Pubkey,
    token_idx: usize,
    price_type: OracleType,
) -> Result<()> {
    let current_index: usize = load_current_index_checked(instruction_sysvar_account_info)?.into();
    let instruction_count = load_instruction_count(instruction_sysvar_account_info)?;

    for ixn in current_index + 1..instruction_count {
        let ix = load_instruction_at_checked(ixn, instruction_sysvar_account_info)?;
        if is_refresh_of_other_feed(&ix, oracle_prices) {
            kmsg!(
                "Refresh of tk {} ({:?}) followed by ix {}, which refreshes another feed",
                token_idx,
                price_type,
                ixn
            );
            return err!(ScopeError::RefreshWithUnexpectedIxs);
        }
    }

    Ok(())
}

/// The number of instructions in the transaction, which the instructions sysvar starts with.
fn load_instruction_count(instruction_sysvar_account_info: &AccountInfo) -> Result<usize> {
    let data = instruction_sysvar_account_info.try_borrow_data()?;
    let Some(&[low, high]) = data.get(..2) else {
        return Err(ProgramError::InvalidAccountData.into());
    };
    Ok(usize::from(u16::from_le_bytes([low, high])))
}

/// Whether `ix` is a price refresh of a feed other than the one whose prices account is
/// `oracle_prices`. `has_one` binds that account to the feed's mapping.
fn is_refresh_of_other_feed(ix: &Instruction, oracle_prices: &Pubkey) -> bool {
    if ix.program_id != PROGRAM_ID {
        return false;
    }
    let is_ix = |discriminator: &[u8]| ix.data.starts_with(discriminator);
    let oracle_prices_index = if is_ix(RefreshPriceList::DISCRIMINATOR) {
        0
    } else if is_ix(RefreshChainlinkPrice::DISCRIMINATOR)
        || is_ix(RefreshPythLazerPrice::DISCRIMINATOR)
    {
        1 // After the user.
    } else {
        return false;
    };
    ix.accounts.get(oracle_prices_index).map(|meta| meta.pubkey) != Some(*oracle_prices)
}
