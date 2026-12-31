#![allow(clippy::result_large_err)] //Needed because we can't change Anchor result type

// Above the modules, so it hides the Anchor prelude's `msg!`, which allocates each formatted line.
#[allow(unused_macros)]
macro_rules! msg {
    ($($t:tt)*) => {
        compile_error!("log with `kmsg!`")
    };
}

pub mod compat;
pub mod errors;
pub mod oracles;
pub mod program_id;
pub mod states;
pub mod utils;

mod handlers;

// Local use
use std::convert::TryInto;

pub use ::anchor_lang;
use anchor_lang::prelude::*;
pub use chainlink_streams_report;
use handlers::*;
pub use num_enum;
use program_id::PROGRAM_ID;
pub use pyth_lazer_protocol;
pub use pyth_lazer_solana_contract;
pub use raydium_amm_v3;
pub(crate) use utils::macros::{debug, info, warn, warn_sized};
pub use whirlpool;

pub use crate::{
    errors::*,
    handlers::handler_update_mapping_and_metadata::{
        UpdateOracleMappingAndMetadataEntriesWithId, UpdateOracleMappingAndMetadataEntry,
    },
    states::{DatedPrice, Price},
    utils::scope_chain,
};

declare_id!(PROGRAM_ID);

// Note: Need to be directly integer value to not confuse the IDL generator
pub const MAX_ENTRIES_U16: u16 = 512;
// Note: Need to be directly integer value to not confuse the IDL generator
pub const MAX_ENTRIES: usize = 512;
pub const VALUE_BYTE_ARRAY_LEN: usize = 32;

#[program]
pub mod scope {

    use super::*;

    pub fn initialize(ctx: Context<Initialize>, feed_name: String) -> Result<()> {
        handler_initialize::process(ctx, feed_name)
    }

    /// Append the feed's refresh authority as the final signer after all oracle accounts. A permissioned feed skips the update if the signature is absent.
    /// Refresh CPI-based entries such as `KlendCTokenExchangeRate` individually because a CPI failure aborts the transaction.
    ///
    /// This ix must be a top-level instruction, not called through a CPI. Only Compute Budget,
    /// Ed25519, Lighthouse, Canary and Scope instructions may precede it in its transaction.
    ///
    /// After an `ExponentTranching` refresh, every later price refresh in the transaction, including
    /// `refresh_chainlink_price` and `refresh_pyth_lazer_price`, must use the same `oracle_prices`
    /// account. Use separate transactions to refresh Exponent entries on different feeds.
    pub fn refresh_price_list<'info>(
        ctx: Context<'info, RefreshList<'info>>,
        tokens: Vec<u16>,
    ) -> Result<()> {
        handler_refresh_prices::refresh_price_list(ctx, &tokens)
    }

    /// On a permissioned feed, a missing final authority signer skips verification and the price update.
    ///
    /// This ix must be a top-level instruction, not called through a CPI. Only Compute Budget,
    /// Ed25519, Lighthouse, Canary and Scope instructions may precede it in its transaction.
    pub fn refresh_chainlink_price<'info>(
        ctx: Context<'info, RefreshChainlinkPrice<'info>>,
        token: u16,
        serialized_chainlink_report: Vec<u8>,
    ) -> Result<()> {
        handler_refresh_chainlink_price::refresh_chainlink_price(
            ctx,
            token,
            serialized_chainlink_report,
        )
    }

    /// Supply tokens in payload order. On a permissioned feed, a missing final authority signer skips the verifier CPI and the price update.
    ///
    /// This ix must be a top-level instruction, not called through a CPI. Only Compute Budget,
    /// Ed25519, Lighthouse, Canary and Scope instructions may precede it in its transaction.
    pub fn refresh_pyth_lazer_price<'info>(
        ctx: Context<'info, RefreshPythLazerPrice<'info>>,
        tokens: Vec<u16>,
        serialized_pyth_message: Vec<u8>,
        ed25519_instruction_index: u16,
    ) -> Result<()> {
        handler_refresh_pyth_lazer_price::refresh_pyth_lazer_price(
            ctx,
            &tokens,
            serialized_pyth_message,
            ed25519_instruction_index,
        )
    }

    pub fn update_mapping_and_metadata(
        ctx: Context<UpdateOracleMappingAndMetadata>,
        feed_name: String,
        updates: Vec<UpdateOracleMappingAndMetadataEntriesWithId>,
    ) -> Result<()> {
        let _feed_name = feed_name;
        handler_update_mapping_and_metadata::process(ctx, updates)
    }

    pub fn reset_twap(ctx: Context<ResetTwap>, token: u64, feed_name: String) -> Result<()> {
        let entry_id: usize = token
            .try_into()
            .map_err(|_| ScopeError::OutOfRangeIntegralConversion)?;
        handler_reset_twap::process(ctx, entry_id, feed_name)
    }

    pub fn set_admin_cached(
        ctx: Context<SetAdminCached>,
        new_admin: Pubkey,
        feed_name: String,
    ) -> Result<()> {
        handler_set_admin_cached::process(ctx, new_admin, feed_name)
    }

    pub fn approve_admin_cached(ctx: Context<ApproveAdminCached>, feed_name: String) -> Result<()> {
        handler_approve_admin_cached::process(ctx, feed_name)
    }

    pub fn create_mint_map(
        ctx: Context<CreateMintMap>,
        seed_pk: Pubkey,
        seed_id: u64,
        bump: u8,
        scope_chains: Vec<[u16; 4]>,
    ) -> Result<()> {
        handler_create_mint_map::process(ctx, seed_pk, seed_id, bump, scope_chains)
    }

    pub fn close_mint_map(ctx: Context<CloseMintMap>) -> Result<()> {
        handler_close_mint_map::process(ctx)
    }

    pub fn resume_suspended_price_v2(
        ctx: Context<ResumeSuspendedPrice>,
        token: u16,
        feed_name: String,
        approved_multiplier: f64,
    ) -> Result<()> {
        // `feed_name` is used in `ResumeSuspendedPrice` for computing the seeds of the Configuration account
        let _ = feed_name;
        handler_resume_suspended_price::process(ctx, token, approved_multiplier)
    }

    /// Deprecated: use `resume_suspended_price_v2`, which names the multiplier it approves rather
    /// than the price data the entry holds.
    pub fn resume_suspended_price(
        ctx: Context<ResumeSuspendedPrice>,
        token: u16,
        feed_name: String,
        expected_price_data: [u8; 24],
    ) -> Result<()> {
        let _ = (ctx, token, feed_name, expected_price_data);
        err!(ScopeError::DeprecatedInstruction)
    }

    /// Deprecated: use `resume_suspended_price_v2` instead. This one names no multiplier to
    /// approve, so it now errors instead of resuming.
    pub fn resume_chainlinkx_price(
        ctx: Context<ResumeSuspendedPrice>,
        token: u16,
        feed_name: String,
    ) -> Result<()> {
        // Named as before: the parameters are what the generated args struct and the IDL expose.
        let _ = (ctx, token, feed_name);
        err!(ScopeError::DeprecatedInstruction)
    }

    pub fn freeze_price(
        ctx: Context<FreezePrice>,
        token: u16,
        feed_name: String,
        freeze: bool,
    ) -> Result<()> {
        let _ = feed_name;
        handler_freeze_price::process(ctx, token, freeze)
    }

    pub fn set_emergency_council(
        ctx: Context<SetEmergencyCouncil>,
        new_emergency_council: Pubkey,
        feed_name: String,
    ) -> Result<()> {
        handler_set_emergency_council::process(ctx, new_emergency_council, feed_name)
    }

    /// Require a final signer for feed refreshes. Set the default public key to restore permissionless refreshes.
    pub fn set_refresh_authority(
        ctx: Context<SetRefreshAuthority>,
        new_refresh_authority: Pubkey,
        feed_name: String,
    ) -> Result<()> {
        handler_set_refresh_authority::process(ctx, new_refresh_authority, feed_name)
    }

    pub fn set_resume_authority(
        ctx: Context<SetResumeAuthority>,
        new_resume_authority: Pubkey,
        feed_name: String,
    ) -> Result<()> {
        handler_set_resume_authority::process(ctx, new_resume_authority, feed_name)
    }

    /// Puts in the IDL the types scope-sdk reads from an entry's generic data, which no other
    /// instruction or account reaches. Only in the IDL build: the deployed program doesn't have it.
    #[cfg(feature = "idl-build")]
    #[allow(clippy::too_many_arguments)]
    pub fn idl_missing_types(
        _ctx: Context<IdlMissingTypes>,
        _capped_floored_data: oracles::capped_floored::CappedFlooredData,
        _capped_most_recent_of_data: oracles::capped_most_recent_of::CappedMostRecentOfData,
        _chainlink_x_price_data: oracles::chainlink::ChainlinkXPriceData,
        _condition: oracles::conditional::Condition,
        _conditional_data: oracles::conditional::ConditionalData,
        _ema_type: states::EmaType,
        _most_recent_of_data: oracles::most_recent_of::MostRecentOfData,
        _multiplication_chain_data: oracles::multiplication_chain::MultiplicationChainData,
        _pyth_lazer_data: oracles::pyth_lazer::PythLazerData,
        _pyth_lazer_ema_ref_data: oracles::pyth_lazer::PythLazerEmaRefData,
        _token_2022_multiplier_stored_data: oracles::token_2022_multiplier::Token2022MultiplierStoredData,
    ) -> Result<()> {
        unreachable!("This should never be called")
    }
}

#[cfg(feature = "idl-build")]
#[derive(Accounts)]
pub struct IdlMissingTypes {}
