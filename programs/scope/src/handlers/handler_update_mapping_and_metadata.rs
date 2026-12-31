use anchor_lang::prelude::*;
use kmsg::{kmsg, kmsg_sized};
use strum::IntoEnumIterator;

use crate::{
    oracles::{update_generic_data_must_reset_price, validate_oracle_cfg, OracleType},
    states::{
        token_metadatas::list_set_bit_positions, Configuration, EmaType, OracleMappings,
        OraclePrices, OracleTwaps, TokenMetadata, TokenMetadatas, TwapEnabledBitmask,
    },
    utils::{consts::FULL_BPS, maybe_account, pdas::seeds},
    ScopeError, MAX_ENTRIES, MAX_ENTRIES_U16,
};

// Buffer lengths of the audit lines longer than `kmsg::DEFAULT_LINE_LEN`; the tests check that
// the worst case of each line fits.
const MAPPING_LOG_LEN: usize = 512;
const METADATA_LOG_LEN: usize = 768;
const REF_PRICE_LOG_LEN: usize = 512;
const GROUP_IDS_LOG_LEN: usize = 1024;

#[derive(AnchorSerialize, AnchorDeserialize, Clone, Debug)]
pub enum UpdateOracleMappingAndMetadataEntry {
    /// This will remove the entry from the mapping and reset the price entry
    RemoveEntry,
    /// Updating the mapping config requires to provide the mapping account to the instruction.
    ///
    /// This may trigger a reset of the price entry if:
    /// - The price type is changed
    /// - The price info account is changed
    /// - The generic data is changed and the type requires it
    MappingConfig {
        price_type: OracleType,
        generic_data: [u8; 20],
    },
    /// Setting the price type to one of the TWAP types will reset the price entry
    /// The twap will be enabled automatically on the provided `twap_source` entry
    MappingTwapEntry {
        price_type: OracleType,
        twap_source: u16,
    },
    MappingTwapEnabledBitmask(u8),
    MappingRefPrice {
        ref_price_index: Option<u16>,
        ref_price_tolerance_bps: Option<u16>,
    },
    MetadataName(String),
    MetadataMaxPriceAgeSlots(u64),
    MetadataGroupIdsBitset(u64),
    MetadataEagerEvalBps(u16),
}

#[derive(AnchorSerialize, AnchorDeserialize, Clone)]
pub struct UpdateOracleMappingAndMetadataEntriesWithId {
    pub entry_id: u16,
    pub updates: Vec<UpdateOracleMappingAndMetadataEntry>,
}

impl UpdateOracleMappingAndMetadataEntriesWithId {
    pub fn new(entry_id: u16, updates: Vec<UpdateOracleMappingAndMetadataEntry>) -> Self {
        Self { entry_id, updates }
    }
}

/// Handler expects as remaining accounts a `price_info` for each
/// `UpdateOracleMappingAndMetadataEntry::MappingConfig`
/// Entry type when `price_info` is not used are expected to be `crate::ID`
#[derive(Accounts)]
#[instruction(
    feed_name: String,
    updates: Vec<UpdateOracleMappingAndMetadataEntriesWithId>,
)]
pub struct UpdateOracleMappingAndMetadata<'info> {
    pub admin: Signer<'info>,

    #[account(
        seeds = [seeds::CONFIG, feed_name.as_bytes()],
        bump,
        has_one = admin,
        has_one = oracle_mappings,
        has_one = oracle_prices,
        has_one = oracle_twaps,
        has_one = tokens_metadata,
    )]
    pub configuration: AccountLoader<'info, Configuration>,

    #[account(mut)]
    pub oracle_mappings: AccountLoader<'info, OracleMappings>,

    #[account(mut)]
    pub tokens_metadata: AccountLoader<'info, TokenMetadatas>,

    /// Price entry will be reset if the corresponding mapping changes
    #[account(mut, has_one = oracle_mappings)]
    pub oracle_prices: AccountLoader<'info, OraclePrices>,

    /// Twap entry will be reset if the corresponding mapping changes
    #[account(mut, has_one = oracle_mappings, has_one = oracle_prices)]
    pub oracle_twaps: AccountLoader<'info, OracleTwaps>,
}

pub fn process(
    ctx: Context<UpdateOracleMappingAndMetadata>,
    updates: Vec<UpdateOracleMappingAndMetadataEntriesWithId>,
) -> Result<()> {
    // Sanity check, remaining accounts is at most the number of entry modified
    require_gte!(
        updates.len(),
        ctx.remaining_accounts.len(),
        ScopeError::UnexpectedAccount
    );

    // Load accounts
    let mut oracle_mappings = ctx.accounts.oracle_mappings.load_mut()?;
    let mut tokens_metadata = ctx.accounts.tokens_metadata.load_mut()?;
    let metadatas = &mut tokens_metadata.metadatas_array;
    let mut oracle_prices = ctx.accounts.oracle_prices.load_mut()?;
    let mut oracle_twaps = ctx.accounts.oracle_twaps.load_mut()?;
    let clock = Clock::get()?;

    let mut price_info_iter = ctx.remaining_accounts.iter();

    for entry in updates {
        let UpdateOracleMappingAndMetadataEntriesWithId {
            entry_id,
            updates: entry_updates,
        } = entry;
        let entry_id: usize = entry_id.into();
        require_gt!(MAX_ENTRIES, entry_id, ScopeError::BadTokenNb);

        // Block updates on frozen entries
        require!(
            !oracle_mappings.is_frozen(entry_id),
            ScopeError::PriceFrozen
        );

        let current_type = oracle_mappings.get_entry_type(entry_id)?;
        let current_mapping_pk = oracle_mappings.get_entry_mapping_pk(entry_id);

        kmsg!("**********************************");
        let old_name = if oracle_mappings.is_entry_used(entry_id) {
            let name = metadatas[entry_id].get_name();
            kmsg!(
                "Updating entry {entry_id} - \"{name}\" of type {current_type:?} - pk {current_mapping_pk:?} with {} updates",
                entry_updates.len()
            );
            name.to_string()
        } else {
            kmsg!(
                "Updating unused entry {entry_id} with {} updates",
                entry_updates.len()
            );

            // Reset all fields to work from a clean state
            oracle_mappings.reset_entry(entry_id);
            oracle_prices.reset_entry(entry_id);
            oracle_twaps.reset_entry(entry_id);
            metadatas[entry_id].reset();

            "<unused>".to_string()
        };

        // To ensure that mapping is updated only once per entry (sanity check).
        let mut mapping_has_been_updated = false;
        let mut mapping_updated_check = move || {
            if mapping_has_been_updated {
                kmsg!("Mapping config updated twice for the same entry");
                return err!(ScopeError::InvalidUpdateSequenceOrAccounts);
            }
            mapping_has_been_updated = true;
            Ok(())
        };

        kmsg!("Before updates:");
        kmsg_sized!(
            MAPPING_LOG_LEN,
            "{:?}",
            oracle_mappings.to_debug_print_entry(entry_id)
        );
        kmsg_sized!(METADATA_LOG_LEN, "{:?}", metadatas[entry_id]);

        for update in entry_updates {
            match update {
                UpdateOracleMappingAndMetadataEntry::RemoveEntry => {
                    mapping_updated_check()?;

                    kmsg!("Removing entry");
                    oracle_mappings.reset_entry(entry_id);
                    oracle_prices.reset_entry(entry_id);
                    oracle_twaps.reset_entry(entry_id);
                    metadatas[entry_id].reset();
                }
                UpdateOracleMappingAndMetadataEntry::MappingConfig {
                    price_type: new_price_type,
                    generic_data: new_generic_data,
                } => {
                    mapping_updated_check()?;

                    if new_price_type.is_twap() {
                        kmsg!("Use MappingTwapEntry to set TWAP entries");
                        return err!(ScopeError::InvalidUpdateSequenceOrAccounts);
                    }

                    let price_info = price_info_iter
                        .next()
                        .ok_or(ScopeError::MissingPriceAccount)?;
                    let price_info_pk = price_info.key();
                    let price_info_opt = maybe_account(price_info);
                    if price_info_opt.is_none() {
                        kmsg!("Set oracle mapping to type {new_price_type:?} and generic data {new_generic_data:?} (no account)",);
                    } else {
                        kmsg!(
                            "Set oracle mapping to type {new_price_type:?} with price info {price_info_pk} and generic data {new_generic_data:?}",
                        );
                    }

                    // Validate the oracle configuration may print more details
                    validate_oracle_cfg(
                        new_price_type,
                        price_info_opt,
                        &new_generic_data,
                        &clock,
                        u16::try_from(entry_id).map_err(|_| ScopeError::BadTokenNb)?,
                    )?;

                    // The slot is shared: twap source for TWAP types, ref-price tolerance
                    // otherwise. The twap source is part of the old type's config, so replacing
                    // the type stales it; the tolerance is independent of the type and only
                    // MappingRefPrice updates it.
                    if current_type.is_twap() {
                        oracle_mappings.twap_source_or_ref_price_tolerance_bps[entry_id] = u16::MAX;
                    }

                    let new_mapping_pk = price_info_opt.map(|a| a.key());

                    if current_type != new_price_type
                        || current_mapping_pk != new_mapping_pk
                        || update_generic_data_must_reset_price(new_price_type)
                    {
                        kmsg!("Resetting price due to mapping config update");
                        oracle_prices.reset_entry(entry_id);
                        oracle_twaps.reset_entry(entry_id);
                    }

                    oracle_mappings.set_entry_mapping(
                        entry_id,
                        new_mapping_pk,
                        new_price_type,
                        new_generic_data,
                    );
                }
                UpdateOracleMappingAndMetadataEntry::MappingTwapEntry {
                    price_type: new_price_type,
                    twap_source,
                } => {
                    mapping_updated_check()?;

                    // A self-referencing TWAP source is always a config mistake: the entry would
                    // sample the accumulator it reads, which no refresh can ever fill.
                    require!(
                        usize::from(twap_source) != entry_id,
                        ScopeError::TwapSourceSelfReference
                    );

                    let target_name =
                        maybe_get_entry_name(&oracle_mappings, metadatas, twap_source.into());

                    if current_type == new_price_type {
                        let current_twap_source = oracle_mappings.get_twap_source(entry_id);
                        match current_twap_source {
                            Some(current_twap_source) => {
                                kmsg!(
                                    "Set TWAP source from {current_twap_source} to {twap_source} - \"{target_name}\"",
                                );
                            }
                            None => {
                                kmsg!("WARNING: current TWAP source is not defined; setting it to {twap_source} - \"{target_name}\"",);
                            }
                        }
                    } else {
                        kmsg!("Set oracle mapping to {new_price_type:?} source {twap_source} - \"{target_name}\"",);
                    }

                    oracle_mappings.set_twap_source(entry_id, new_price_type, twap_source)?;
                    // A TWAP entry has no ref-price check: the shared slot now holds the source,
                    // so it cannot carry a tolerance. Clear the reference a previous type set,
                    // otherwise the refresh would check the TWAP against it at the default
                    // tolerance.
                    oracle_mappings.set_ref_price(entry_id, None);

                    let new_ema_type = new_price_type.to_ema_type()?;
                    if !oracle_mappings.is_entry_used(twap_source.into()) {
                        kmsg!("WARNING: TWAP source entry {twap_source} is not defined",);
                    } else if !oracle_mappings
                        .is_twap_enabled_for_ema_type(twap_source.into(), new_ema_type)
                    {
                        kmsg!("WARNING: TWAP source entry {twap_source} does not have TWAP type {new_ema_type:?} enabled",);
                    }

                    oracle_prices.reset_entry(entry_id);
                    oracle_twaps.reset_entry(entry_id);
                }
                UpdateOracleMappingAndMetadataEntry::MappingTwapEnabledBitmask(
                    twap_enabled_bitmask,
                ) => {
                    let twap_enabled_bitmask = TwapEnabledBitmask::try_from(twap_enabled_bitmask)?;
                    if twap_enabled_bitmask == oracle_mappings.get_twap_enabled_bitmask(entry_id) {
                        kmsg!("Twap enabled bitmask is already {twap_enabled_bitmask:?}, skipping",);
                        continue;
                    }
                    for ema_type in EmaType::iter() {
                        if !oracle_mappings.is_twap_enabled_for_ema_type(entry_id, ema_type)
                            && twap_enabled_bitmask.is_twap_enabled_for_ema_type(ema_type)
                        {
                            kmsg!("Enabling {ema_type:?} TWAP",);
                        } else if oracle_mappings.is_twap_enabled_for_ema_type(entry_id, ema_type)
                            && !twap_enabled_bitmask.is_twap_enabled_for_ema_type(ema_type)
                        {
                            kmsg!("Disabling {ema_type:?} TWAP",);
                        }
                    }

                    oracle_mappings.set_twap_enabled_bitmask(entry_id, twap_enabled_bitmask);
                    oracle_twaps.reset_entry(entry_id);
                }
                UpdateOracleMappingAndMetadataEntry::MappingRefPrice {
                    ref_price_index,
                    ref_price_tolerance_bps,
                } => {
                    let old_ref_price = oracle_mappings.get_ref_price(entry_id);
                    let old_ref_price_tolerance_bps =
                        oracle_mappings.get_ref_price_tolerance_bps(entry_id);
                    let old_target_name = old_ref_price.as_ref().map(|id| {
                        maybe_get_entry_name(&oracle_mappings, metadatas, usize::from(*id))
                    });

                    let target_name = ref_price_index.as_ref().map(|id| {
                        maybe_get_entry_name(&oracle_mappings, metadatas, usize::from(*id))
                    });
                    kmsg_sized!(REF_PRICE_LOG_LEN, "Updating ref price from \"{old_target_name:?}\" - {old_ref_price:?} - {old_ref_price_tolerance_bps:?}bps to \"{target_name:?}\" - {ref_price_index:?} - {ref_price_tolerance_bps:?}bps",);

                    if let Some(ref_price_index) = ref_price_index {
                        require_gt!(MAX_ENTRIES_U16, ref_price_index, ScopeError::BadTokenNb);
                        // A self-reference ref price is always a config mistake.
                        require!(
                            usize::from(ref_price_index) != entry_id,
                            ScopeError::RefPriceSelfReference
                        );
                        if !oracle_mappings.is_entry_used(ref_price_index.into()) {
                            kmsg!(
                                "WARNING: Reference price entry {ref_price_index} is not defined",
                            );
                        }
                    }
                    oracle_mappings.set_ref_price(entry_id, ref_price_index);
                    oracle_mappings
                        .set_ref_price_tolerance_bps(entry_id, ref_price_tolerance_bps)?;
                }
                UpdateOracleMappingAndMetadataEntry::MetadataName(new_name) => {
                    kmsg!("Setting token metadata name from \"{old_name}\" to \"{new_name}\"",);
                    metadatas[entry_id].set_name(&new_name);
                }
                UpdateOracleMappingAndMetadataEntry::MetadataMaxPriceAgeSlots(max_age_slots) => {
                    kmsg!(
                        "Setting token max age (in slots) from {} to {}",
                        metadatas[entry_id].max_age_price_slots,
                        max_age_slots
                    );
                    metadatas[entry_id].max_age_price_slots = max_age_slots;
                }
                UpdateOracleMappingAndMetadataEntry::MetadataGroupIdsBitset(bitset) => {
                    let old_bitset = metadatas[entry_id].group_ids_bitset;
                    kmsg_sized!(
                        GROUP_IDS_LOG_LEN,
                        "Setting token group IDs\n\
                        from: raw {} == binary {:#b} == positions {:?}\n\
                          to: raw {} == binary {:#b} == positions {:?}",
                        old_bitset,
                        old_bitset,
                        list_set_bit_positions(old_bitset),
                        bitset,
                        bitset,
                        list_set_bit_positions(bitset),
                    );
                    metadatas[entry_id].group_ids_bitset = bitset;
                }
                UpdateOracleMappingAndMetadataEntry::MetadataEagerEvalBps(
                    eager_eval_price_move_bps,
                ) => {
                    require_gte!(
                        FULL_BPS,
                        eager_eval_price_move_bps,
                        ScopeError::EagerEvalBpsOutOfRange
                    );
                    kmsg!(
                        "Setting token eager eval threshold (in bps) from {} to {}",
                        metadatas[entry_id].eager_eval_price_move_bps,
                        eager_eval_price_move_bps
                    );
                    metadatas[entry_id].eager_eval_price_move_bps = eager_eval_price_move_bps;
                }
            }
        }

        kmsg!("After updates:");
        kmsg_sized!(
            MAPPING_LOG_LEN,
            "{:?}",
            oracle_mappings.to_debug_print_entry(entry_id)
        );
        kmsg_sized!(METADATA_LOG_LEN, "{:?}", metadatas[entry_id]);
    }

    Ok(())
}

fn maybe_get_entry_name<'a>(
    oracle_mappings: &'_ OracleMappings,
    metadatas: &'a [TokenMetadata],
    entry_id: usize,
) -> &'a str {
    if oracle_mappings.is_entry_used(entry_id) {
        metadatas[entry_id].get_name()
    } else {
        "<unused>"
    }
}
