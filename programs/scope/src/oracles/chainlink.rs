use anchor_lang::prelude::*;
use chainlink_streams_report::{
    feed_id::ID as FeedID,
    report::{
        v10::ReportDataV10, v3::ReportDataV3, v7::ReportDataV7, v8::ReportDataV8, v9::ReportDataV9,
    },
};
use decimal_wad::{
    common::{TryMul, TrySub, WAD},
    decimal::{Decimal, U192},
};
use num_bigint::BigInt;
use num_enum::{IntoPrimitive, TryFromPrimitive};
use num_traits::ToPrimitive;
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::{
    debug,
    errors::ScopeError,
    info,
    utils::{
        consts::{
            AUTO_APPROVAL_ANCHOR_PERIOD_S, FULL_BPS, MAX_DAILY_AUTO_APPROVAL_BPS,
            NANOSECONDS_PER_SECOND,
        },
        math::{check_confidence_interval_decimal, estimate_slot_update_from_ts},
    },
    warn, DatedPrice, Price, ScopeResult,
};

const PRICE_STALENESS_S: u64 = 60;
const NAV_REPORT_STALENESS_IN_MS: u64 = 7 * 24 * 60 * 60 * 1000; // 7 days in milliseconds

// For xStocks the Chainlink report contains a `activation_date_time` timestamp that points to
// when a corporate action would take place (stock split, dividend) and a multiplier becomes current
// Our current design is to suspend the refresh of the price a certain period of time (given by this constant)
// before the `activation_date_time` and manually resume it later
const V10_TIME_PERIOD_BEFORE_ACTIVATION_TO_SUSPEND_S: i64 = 24 * 60 * 60; // 24 hours

/// The oldest ChainlinkX report a refresh accepts, bounding the delay between fetching a report
/// off-chain and processing it on-chain. The entry's reference multiplier is taken from the report,
/// so an old signed report must not set it; the price's own freshness is the entry's max age.
const V10_MAX_REPORT_AGE_S: u64 = 2 * 60;

/// The approved multiplier and the one in a report may differ by at most the approved value
/// divided by this. An exact match is not possible: the approval is an `f64`, the report a
/// decimal. Kept generous on purpose: the report's last digit is a fixed 1e-18, so a tighter
/// relative tolerance would reject correctly typed approvals for small multipliers.
const APPROVED_MULTIPLIER_TOLERANCE_DENOMINATOR: u64 = 1_000_000_000_000;

#[derive(IntoPrimitive, TryFromPrimitive, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum ReportDataMarketStatus {
    Unknown = 0,
    Closed,
    Open,
}

#[derive(
    IntoPrimitive,
    TryFromPrimitive,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
    AnchorSerialize,
    AnchorDeserialize,
    Default,
)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[borsh(use_discriminant = false)]
#[repr(u8)]
pub enum MarketStatusBehavior {
    #[default]
    AllUpdates = 0,
    Open,
    OpenAndPrePost,
}

/// # Ripcord Flag
/// - `0` (false): Feed's data provider is OK. Fund's data provider and accuracy is as expected.
/// - `1` (true): Feed's data provider is flagging a pause. Data provider detected outliers,
///   deviated thresholds, or operational issues. **DO NOT consume NAV data when ripcord=1.**
#[derive(IntoPrimitive, TryFromPrimitive, Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum ReportDataV9RipcordFlag {
    Normal = 0,
    Paused,
}

// This gives the result of a price update refresh operation
#[derive(Debug, PartialEq, Eq)]
pub enum PriceUpdateResult {
    // The result of a standard price update operation with a new updated price
    Updated,
    // For xStocks, when we've entered the blackout period before an `activation_date_time`
    // the existing price is suspended rather than updating to a new price
    SuspendExistingPrice,
}

pub trait GenericDataConvertible<const N: usize>
where
    Self: AnchorSerialize + AnchorDeserialize + Sized + 'static,
{
    const TYPE_NAME: &'static str;

    fn from_generic_data(mut buff: &[u8]) -> ScopeResult<Self> {
        Self::deserialize(&mut buff).map_err(|_| {
            msg!("Failed to deserialize {}", Self::TYPE_NAME);
            ScopeError::InvalidGenericData
        })
    }

    fn to_generic_data(&self) -> [u8; N] {
        let mut buff = [0u8; N];
        let mut writer = &mut buff[..];
        self.serialize(&mut writer)
            .unwrap_or_else(|_| panic!("Failed to serialize {}", Self::TYPE_NAME));
        buff
    }
}

/// Price data for standard Chainlink types (v3, v7, v8, v9)
#[derive(Debug, AnchorDeserialize, AnchorSerialize)]
pub struct ChainlinkStandardPriceData {
    pub observations_timestamp: u64,
}

impl ChainlinkStandardPriceData {
    pub fn new(observations_timestamp: u64) -> Self {
        Self {
            observations_timestamp,
        }
    }
}

/// Price data for ChainlinkX type (v10)
///
/// The entry may price a multiplier only while it is *approved*: named by an operator in a
/// resume, adopted by the entry on its first refresh, or, where an auto approval threshold is
/// configured, within that threshold of the reference. Anything else suspends the entry.
#[derive(Debug, AnchorDeserialize, AnchorSerialize)]
pub struct ChainlinkXPriceData {
    pub observations_timestamp: u64,
    pub suspended: bool,
    /// One timestamp, whose meaning is based on `suspended`:
    /// - while suspended: the activation the report announced for the switch the entry suspended
    ///   on, as the `u32` the report carries;
    /// - when not suspended: when the reference was set, which is when its 24h period started.
    ///
    /// `0` when there is neither. A `u32` because the whole record has to fit the entry's 24
    /// bytes, so a period start past 2106 cannot be recorded and the refresh rejects it.
    pub activation_date_time: u32,
    /// Raw `f64` bits of one multiplier, whose meaning is based on `suspended`:
    /// - while suspended: the value a resume approved, and the price comes back only once a report
    ///   carries it, or one within the threshold of it;
    /// - when not suspended: the reference auto approval measures a change against.
    ///
    /// `None` on an entry that has published nothing yet, which takes whatever the next report
    /// carries.
    pub approved_multiplier_bits: Option<u64>,
}

impl ChainlinkXPriceData {
    pub fn new(
        observations_timestamp: u64,
        suspended: bool,
        activation_date_time: u32,
        approved_multiplier_bits: Option<u64>,
    ) -> Self {
        Self {
            observations_timestamp,
            suspended,
            activation_date_time,
            approved_multiplier_bits,
        }
    }
}

impl GenericDataConvertible<24> for ChainlinkStandardPriceData {
    const TYPE_NAME: &'static str = "ChainlinkStandardPriceData";
}

impl GenericDataConvertible<24> for ChainlinkXPriceData {
    const TYPE_NAME: &'static str = "ChainlinkXPriceData";
}

impl GenericDataConvertible<20> for MarketStatusBehavior {
    const TYPE_NAME: &'static str = "MarketStatusBehavior";
}

/// Release note: the daily auto approval threshold was added later, and a mapping written before
/// it existed is read correctly as threshold zero after the release of the threshold.
#[derive(Debug, Default, PartialEq, Eq, AnchorDeserialize, AnchorSerialize)]
pub struct ChainlinkXMappingData {
    pub market_status_behavior: MarketStatusBehavior,
    /// A multiplier within this many bps of the reference is published without a resume, and an
    /// announced switch within it triggers no blackout. Zero means every change suspends, except
    /// one smaller than the tolerance of `APPROVED_MULTIPLIER_TOLERANCE_DENOMINATOR`. The
    /// reference is replaced on a fixed 24h period: the last value published before the boundary
    /// can sit this far below the old reference and the first report after it, this far above,
    /// becomes the new one, so two consecutive published values can be about three times this
    /// apart.
    pub daily_auto_approval_bps: u16,
}

impl GenericDataConvertible<20> for ChainlinkXMappingData {
    const TYPE_NAME: &'static str = "ChainlinkXMappingData";
}

impl ChainlinkXMappingData {
    /// The threshold, refused above `MAX_DAILY_AUTO_APPROVAL_BPS`. A mapping written before the
    /// field existed was never checked past byte 0, so its bytes are trusted only within the bound.
    pub fn checked_daily_auto_approval_bps(&self) -> ScopeResult<u16> {
        if self.daily_auto_approval_bps > MAX_DAILY_AUTO_APPROVAL_BPS {
            warn!(
                "Auto approval threshold {} bps is above the maximum {MAX_DAILY_AUTO_APPROVAL_BPS}",
                self.daily_auto_approval_bps
            );
            return Err(ScopeError::AutoApprovalBpsOutOfRange);
        }
        Ok(self.daily_auto_approval_bps)
    }
}

fn validate_report_feed_id(feed_id: &FeedID, mapping: &Pubkey) -> ScopeResult<()> {
    if feed_id.0 != mapping.to_bytes() {
        warn!("The chainlink report provided {} does not match the expected feed id in the mapping {}",
            feed_id.to_hex_string(),
            FeedID(mapping.to_bytes()).to_hex_string()
        );
        return Err(ScopeError::PriceNotValid);
    }
    Ok(())
}

fn validate_observations_timestamp(
    observations_ts: u64,
    last_observations_ts: u64,
    clock: &Clock,
) -> ScopeResult<(u64, u64, u64)> {
    let current_onchain_ts: u64 = clock
        .unix_timestamp
        .try_into()
        .expect("Invalid clock timestamp");

    if observations_ts <= last_observations_ts {
        warn!("An outdated report was provided");
        return Err(ScopeError::BadTimestamp);
    }

    let price_ts = u64::min(observations_ts, current_onchain_ts);
    let last_updated_slot = estimate_slot_update_from_ts(clock, price_ts);

    Ok((price_ts, last_updated_slot, last_observations_ts))
}

fn validate_report_based_on_market_status(
    report_market_status: u32,
    report_last_update_timestamp: u64,
    market_status_behavior: MarketStatusBehavior,
    clock: &Clock,
) -> ScopeResult<()> {
    // `last_update_timestamp` is in nanoseconds
    let now_timestamp_u64 =
        u64::try_from(clock.unix_timestamp).map_err(|_| ScopeError::ConversionFailure)?;
    let price_is_stale = report_last_update_timestamp
        < (now_timestamp_u64.saturating_sub(PRICE_STALENESS_S)) * NANOSECONDS_PER_SECOND;

    let market_status = ReportDataMarketStatus::try_from(report_market_status)
        .map_err(|_| ScopeError::ConversionFailure)?;

    match market_status_behavior {
        MarketStatusBehavior::Open => {
            // Reject all prices that are not during market open, or are during market open but price is stale
            // (which means unexpected market pause)
            if market_status != ReportDataMarketStatus::Open {
                debug!("ChainlinkRWA type DuringOpen: price received outside of market hours, rejecting update");
                return Err(ScopeError::OutsideMarketHours);
            }
            if price_is_stale {
                warn!("ChainlinkRWA type DuringOpen: price is stale (unexpected market pause), rejecting update");
                return Err(ScopeError::PriceNotValid);
            }
        }
        MarketStatusBehavior::OpenAndPrePost => {
            // Accept all prices that are not stale, which means that the update is either during market open,
            // or during pre and post market hours
            if market_status == ReportDataMarketStatus::Unknown {
                warn!("ChainlinkRWA type DuringOpenAndPrePost: market status is unknown, rejecting update");
                return Err(ScopeError::PriceNotValid);
            }
            if price_is_stale {
                if market_status == ReportDataMarketStatus::Closed {
                    debug!("ChainlinkRWA type DuringOpenAndPrePost: price is stale during market closed hours");
                    return Err(ScopeError::OutsideMarketHours);
                } else {
                    warn!(
                        "ChainlinkRWA type DuringOpenAndPrePost: price is stale, rejecting update"
                    );
                    return Err(ScopeError::PriceNotValid);
                }
            }
        }
        MarketStatusBehavior::AllUpdates => (),
    }

    Ok(())
}

pub fn update_price_v3(
    dated_price: &mut DatedPrice,
    mapping: Pubkey,
    mapping_generic_data: &[u8],
    clock: &Clock,
    chainlink_report: &ReportDataV3,
) -> ScopeResult<PriceUpdateResult> {
    validate_report_feed_id(&chainlink_report.feed_id, &mapping)?;

    // Parse existing price data
    let existing_price_data =
        ChainlinkStandardPriceData::from_generic_data(&dated_price.generic_data)?;
    let (unix_timestamp, last_updated_slot, _) = validate_observations_timestamp(
        chainlink_report.observations_timestamp.into(),
        existing_price_data.observations_timestamp,
        clock,
    )?;

    let price_dec = chainlink_bigint_value_parse(&chainlink_report.benchmark_price)?;

    let bid_dec = chainlink_bigint_value_parse(&chainlink_report.bid)?;
    let ask_dec = chainlink_bigint_value_parse(&chainlink_report.ask)?;

    let spread = ask_dec - bid_dec;

    let confidence_factor: u32 =
        AnchorDeserialize::try_from_slice(&mapping_generic_data[..4]).unwrap();
    check_confidence_interval_decimal(price_dec, spread, confidence_factor).inspect_err(|_| {
        warn!(
            "Chainlink provided a price '{price_dec}' with bid '{bid_dec}' and ask\
         '{ask_dec}' not fitting the configured '{confidence_factor}' confidence factor",
        );
    })?;

    let price: Price = price_dec.try_into()?;
    let price_data =
        ChainlinkStandardPriceData::new(chainlink_report.observations_timestamp.into());

    *dated_price = DatedPrice {
        price,
        last_updated_slot,
        unix_timestamp,
        generic_data: price_data.to_generic_data(),
    };

    Ok(PriceUpdateResult::Updated)
}

pub fn update_price_v7(
    dated_price: &mut DatedPrice,
    mapping: Pubkey,
    clock: &Clock,
    chainlink_report: &ReportDataV7,
) -> ScopeResult<PriceUpdateResult> {
    validate_report_feed_id(&chainlink_report.feed_id, &mapping)?;

    // Parse existing price data
    let existing_price_data =
        ChainlinkStandardPriceData::from_generic_data(&dated_price.generic_data)?;
    let (unix_timestamp, last_updated_slot, _) = validate_observations_timestamp(
        chainlink_report.observations_timestamp.into(),
        existing_price_data.observations_timestamp,
        clock,
    )?;

    let price_dec = chainlink_bigint_value_parse(&chainlink_report.exchange_rate)?;
    let price: Price = price_dec.try_into()?;
    let price_data =
        ChainlinkStandardPriceData::new(chainlink_report.observations_timestamp.into());

    *dated_price = DatedPrice {
        price,
        last_updated_slot,
        unix_timestamp,
        generic_data: price_data.to_generic_data(),
    };

    Ok(PriceUpdateResult::Updated)
}

pub fn update_price_v8(
    dated_price: &mut DatedPrice,
    mapping: Pubkey,
    mapping_generic_data: &[u8],
    clock: &Clock,
    chainlink_report: &ReportDataV8,
) -> ScopeResult<PriceUpdateResult> {
    validate_report_feed_id(&chainlink_report.feed_id, &mapping)?;

    // Parse existing price data
    let existing_price_data =
        ChainlinkStandardPriceData::from_generic_data(&dated_price.generic_data)?;
    let (unix_timestamp, last_updated_slot, _) = validate_observations_timestamp(
        chainlink_report.observations_timestamp.into(),
        existing_price_data.observations_timestamp,
        clock,
    )?;

    let market_status_behavior = MarketStatusBehavior::from_generic_data(mapping_generic_data)?;
    validate_report_based_on_market_status(
        chainlink_report.market_status,
        chainlink_report.last_update_timestamp,
        market_status_behavior,
        clock,
    )?;

    let price_dec = chainlink_bigint_value_parse(&chainlink_report.mid_price)?;
    let price: Price = price_dec.try_into()?;
    let price_data =
        ChainlinkStandardPriceData::new(chainlink_report.observations_timestamp.into());

    *dated_price = DatedPrice {
        price,
        last_updated_slot,
        unix_timestamp,
        generic_data: price_data.to_generic_data(),
    };

    Ok(PriceUpdateResult::Updated)
}

pub fn update_price_v9(
    dated_price: &mut DatedPrice,
    mapping: Pubkey,
    clock: &Clock,
    chainlink_report: &ReportDataV9,
) -> ScopeResult<PriceUpdateResult> {
    validate_report_feed_id(&chainlink_report.feed_id, &mapping)?;

    // Parse existing price data
    let existing_price_data =
        ChainlinkStandardPriceData::from_generic_data(&dated_price.generic_data)?;
    let (unix_timestamp, last_updated_slot, _) = validate_observations_timestamp(
        chainlink_report.observations_timestamp.into(),
        existing_price_data.observations_timestamp,
        clock,
    )?;

    // Check if nav_date is older than a week
    let current_time_ms =
        u64::try_from(clock.unix_timestamp).map_err(|_| ScopeError::ConversionFailure)? * 1000;
    if chainlink_report.nav_date + NAV_REPORT_STALENESS_IN_MS < current_time_ms {
        warn!("ChainlinkNAV: nav_date is too old, rejecting nav data");
        return Err(ScopeError::PriceNotValid);
    }

    let ripcord = ReportDataV9RipcordFlag::try_from(chainlink_report.ripcord)
        .map_err(|_| ScopeError::ConversionFailure)?;
    if ripcord == ReportDataV9RipcordFlag::Paused {
        warn!("ChainlinkNAV: feed's data provider is flagging a pause, rejecting nav data");
        return Err(ScopeError::PriceNotValid);
    }

    let price_dec = chainlink_bigint_value_parse(&chainlink_report.nav_per_share)?;
    let price: Price = price_dec.try_into()?;
    let price_data =
        ChainlinkStandardPriceData::new(chainlink_report.observations_timestamp.into());

    *dated_price = DatedPrice {
        price,
        last_updated_slot,
        unix_timestamp,
        generic_data: price_data.to_generic_data(),
    };

    Ok(PriceUpdateResult::Updated)
}

pub fn update_price_v10(
    dated_price: &mut DatedPrice,
    mapping: Pubkey,
    mapping_generic_data: &[u8],
    clock: &Clock,
    chainlink_report: &ReportDataV10,
) -> ScopeResult<PriceUpdateResult> {
    validate_report_feed_id(&chainlink_report.feed_id, &mapping)?;

    // Parse existing price data
    let existing_price_data = ChainlinkXPriceData::from_generic_data(&dated_price.generic_data)?;
    let mapping_data = ChainlinkXMappingData::from_generic_data(mapping_generic_data)?;
    let daily_auto_approval_bps = mapping_data.checked_daily_auto_approval_bps()?;
    let (unix_timestamp, last_updated_slot, last_observations_ts) =
        validate_observations_timestamp(
            chainlink_report.observations_timestamp.into(),
            existing_price_data.observations_timestamp,
            clock,
        )?;
    let report_age_s = u64::try_from(clock.unix_timestamp)
        .map_err(|_| ScopeError::BadTimestamp)?
        .saturating_sub(chainlink_report.observations_timestamp.into());
    if report_age_s > V10_MAX_REPORT_AGE_S {
        warn!(
            "Report observed {report_age_s}s ago, above the {V10_MAX_REPORT_AGE_S}s limit, rejecting update: feed_id={}",
            chainlink_report.feed_id
        );
        return Err(ScopeError::BadTimestamp);
    }

    // A malformed report is rejected rather than acted on through the fields that do parse.
    let price_dec = chainlink_bigint_value_parse(&chainlink_report.price)?;
    let current_multiplier_dec =
        chainlink_bigint_value_parse(&chainlink_report.current_multiplier)?;
    chainlink_bigint_value_parse(&chainlink_report.new_multiplier)?;

    // A suspended price stays suspended until a resume approved a multiplier and a report carries
    // it, or one within the threshold of it. The checks below then decide whether it can be
    // published.
    if existing_price_data.suspended {
        let lifts_the_suspension = match existing_price_data.approved_multiplier_bits {
            Some(approved_bits) => report_multiplier_is_accepted(
                &chainlink_report.current_multiplier,
                approved_bits,
                daily_auto_approval_bps,
            )?,
            None => false,
        };
        if !lifts_the_suspension {
            warn!(
                "Price suspended, rejecting update: feed_id={} activation_date_time={} approved_multiplier={:?} current_multiplier={} new_multiplier={} price={} last_valid_price={:?} market_status={}",
                chainlink_report.feed_id,
                existing_price_data.activation_date_time,
                existing_price_data
                    .approved_multiplier_bits
                    .map(f64::from_bits),
                chainlink_report.current_multiplier,
                chainlink_report.new_multiplier,
                chainlink_report.price,
                dated_price.price,
                chainlink_report.market_status
            );

            return Err(ScopeError::PriceNotValid);
        }
    }

    // The reference the report is judged against: the stored one, or the multiplier the report
    // carries on an entry that has published nothing yet.
    let approved_bits = match existing_price_data.approved_multiplier_bits {
        Some(bits) => bits,
        None => multiplier_bits_from_report(&chainlink_report.current_multiplier)?,
    };
    // A suspended entry was judged by the gate above on this same check.
    let current_is_approved = existing_price_data.suspended
        || report_multiplier_is_accepted(
            &chainlink_report.current_multiplier,
            approved_bits,
            daily_auto_approval_bps,
        )?;

    let now = u32::try_from(clock.unix_timestamp).map_err(|_| ScopeError::BadTimestamp)?;
    // On a suspended entry the timestamp is the activation it suspended on, not a period start.
    // A period is only ever recorded together with a reference, so without one the timestamp is
    // an activation left by a record from before the threshold existed.
    let period_started = (existing_price_data.approved_multiplier_bits.is_some()
        && !existing_price_data.suspended
        && existing_price_data.activation_date_time > 0)
        .then_some(existing_price_data.activation_date_time);
    let period_is_over = period_started.is_some_and(|started| {
        u64::from(now.saturating_sub(started)) >= AUTO_APPROVAL_ANCHOR_PERIOD_S
    });

    if !current_is_approved {
        warn!(
            "Unapproved multiplier, suspending price: feed_id={} approved_multiplier={} daily_auto_approval_bps={} current_multiplier={} new_multiplier={} activation_date_time={} price={} last_valid_price={:?} market_status={}",
            chainlink_report.feed_id,
            f64::from_bits(approved_bits),
            daily_auto_approval_bps,
            chainlink_report.current_multiplier,
            chainlink_report.new_multiplier,
            chainlink_report.activation_date_time,
            chainlink_report.price,
            dated_price.price,
            chainlink_report.market_status
        );

        // A suspension approves nothing: only a resume records a value again.
        let price_data = ChainlinkXPriceData::new(
            last_observations_ts,
            true,
            chainlink_report.activation_date_time,
            None,
        );
        dated_price.generic_data = price_data.to_generic_data();
        return Ok(PriceUpdateResult::SuspendExistingPrice);
    }

    // The reference this refresh leaves behind. It rotates onto the multiplier the report carries
    // once the period is over.
    let reference_bits = if period_is_over {
        multiplier_bits_from_report(&chainlink_report.current_multiplier)?
    } else {
        approved_bits
    };

    // A switch to the value already in effect changes nothing, so it needs no blackout. Neither
    // does one within the threshold of the reference.
    let switch_changes_the_multiplier = chainlink_report.new_multiplier
        != chainlink_report.current_multiplier
        && !report_multiplier_is_auto_approved(
            &chainlink_report.new_multiplier,
            Some(reference_bits),
            daily_auto_approval_bps,
        )?;

    // Check if the price report contains an activation time, and if we've entered the
    // blackout period, suspend the price refresh
    if switch_changes_the_multiplier && chainlink_report.activation_date_time > 0 {
        let activation_time_i64 = i64::from(chainlink_report.activation_date_time);
        let activation_time_lower_bound = activation_time_i64
            .checked_sub(V10_TIME_PERIOD_BEFORE_ACTIVATION_TO_SUSPEND_S)
            .ok_or(ScopeError::BadTimestamp)?;

        if clock.unix_timestamp >= activation_time_lower_bound {
            warn!(
                "Entering the blackout period, suspending price: feed_id={} activation_date_time={} current_multiplier={} new_multiplier={} price={} last_valid_price={:?} market_status={}",
                chainlink_report.feed_id,
                chainlink_report.activation_date_time,
                chainlink_report.current_multiplier,
                chainlink_report.new_multiplier,
                chainlink_report.price,
                dated_price.price,
                chainlink_report.market_status
            );

            // Suspend the price refresh
            let price_data = ChainlinkXPriceData::new(
                last_observations_ts,
                true,
                chainlink_report.activation_date_time,
                None,
            );
            dated_price.generic_data = price_data.to_generic_data();
            return Ok(PriceUpdateResult::SuspendExistingPrice);
        }
    }

    validate_report_based_on_market_status(
        chainlink_report.market_status,
        chainlink_report.last_update_timestamp,
        mapping_data.market_status_behavior,
        clock,
    )?;

    // TODO(liviuc): once Chainlink has added the `total_return_price`, use that
    let multiplied_price: Price = price_dec
        .try_mul(current_multiplier_dec)
        .map_err(|_| ScopeError::MathOverflow)?
        .try_into()?;

    // A period starts when the reference rotates onto a new value, and when a threshold is first
    // configured on an entry that had none.
    let period_start = if daily_auto_approval_bps == 0 {
        0
    } else if period_is_over || period_started.is_none() {
        now
    } else {
        existing_price_data.activation_date_time
    };

    let price_data = ChainlinkXPriceData::new(
        chainlink_report.observations_timestamp.into(),
        false,
        period_start,
        Some(reference_bits),
    );

    *dated_price = DatedPrice {
        price: multiplied_price,
        last_updated_slot,
        unix_timestamp,
        generic_data: price_data.to_generic_data(),
    };

    Ok(PriceUpdateResult::Updated)
}

pub fn validate_mapping_v3(
    price_account: Option<&AccountInfo>,
    generic_data: &[u8],
) -> ScopeResult<()> {
    let Some(account) = price_account else {
        warn!("Chainlink requires a price id as account");
        return Err(ScopeError::UnexpectedAccount);
    };

    let confidence_factor: u32 = AnchorDeserialize::try_from_slice(&generic_data[..4]).unwrap();
    if confidence_factor < 1 {
        warn!("Confidence factor must be a positive integer");
        return Err(ScopeError::InvalidGenericData);
    }

    let feed_id = FeedID(account.key.to_bytes());
    info!(
        "Validating mapping for Chainlink price with feed id: {} and confidence factor of {confidence_factor}",
        feed_id.to_hex_string()
    );

    Ok(())
}

pub fn validate_mapping_v8_v10(
    price_account: Option<&AccountInfo>,
    generic_data: &[u8],
) -> ScopeResult<()> {
    let Some(account) = price_account else {
        warn!("ChainlinkRWA and ChainlinkX require a price id as account");
        return Err(ScopeError::UnexpectedAccount);
    };

    if MarketStatusBehavior::from_generic_data(generic_data).is_err() {
        warn!("Invalid market status behavior passed in");
        return Err(ScopeError::InvalidGenericData);
    }

    let feed_id = FeedID(account.key.to_bytes());
    info!(
        "Validating mapping for ChainlinkRWA/ChainlinkX price with feed id: {}",
        feed_id.to_hex_string()
    );

    Ok(())
}

pub fn validate_mapping_v7_v9(price_account: Option<&AccountInfo>) -> ScopeResult<()> {
    let Some(account) = price_account else {
        warn!("ChainlinkNAV/ChainlinkExchangeRate requires a price id as account");
        return Err(ScopeError::UnexpectedAccount);
    };

    let feed_id = FeedID(account.key.to_bytes());
    info!(
        "Validating mapping for ChainlinkNAV/ChainlinkExchangeRate price with feed id: {}",
        feed_id.to_hex_string()
    );

    Ok(())
}

/// ChainlinkX: `validate_mapping_v8_v10`, plus the auto approval threshold bound.
pub fn validate_mapping_v10(
    price_account: Option<&AccountInfo>,
    generic_data: &[u8],
) -> ScopeResult<()> {
    validate_mapping_v8_v10(price_account, generic_data)?;
    ChainlinkXMappingData::from_generic_data(generic_data)?.checked_daily_auto_approval_bps()?;
    Ok(())
}

/// The approved multiplier as a `Decimal`, which stores a value as an integer scaled by 1e18.
/// `None` for a value that cannot be a multiplier, which then matches no report. The whole and
/// fractional parts are scaled separately, so the product never has to fit a `u128`.
pub fn decimal_from_approved_multiplier(approved: f64) -> Option<Decimal> {
    if !approved.is_finite() || approved < 0.0 {
        return None;
    }
    let whole = approved.trunc();
    let fraction = (approved - whole) * WAD.to_f64()?;
    let scaled = U192::from(whole.to_u128()?)
        .checked_mul(U192::from(WAD))?
        .checked_add(U192::from(fraction.to_u128()?))?;
    Some(Decimal(scaled))
}

/// The multiplier a report carries as the `f64` bits `ChainlinkXPriceData::approved_multiplier_bits`
/// stores. The whole and fractional parts are converted separately so the fraction keeps its
/// precision whatever the whole part is.
fn multiplier_bits_from_report(multiplier: &BigInt) -> ScopeResult<u64> {
    let Decimal(scaled) = chainlink_bigint_value_parse(multiplier)?;
    let wad = U192::from(WAD);
    let to_f64 = |value: U192| {
        u128::try_from(value)
            .ok()
            .and_then(|value| value.to_f64())
            .ok_or(ScopeError::ConversionFailure)
    };
    let multiplier = to_f64(scaled / wad)? + to_f64(scaled % wad)? / to_f64(wad)?;
    Ok(multiplier.to_bits())
}

/// The approved multiplier and how far the one a report carries is from it. `None` on an entry
/// with no approval recorded.
fn approved_and_difference(
    multiplier: &BigInt,
    approved_bits: Option<u64>,
) -> ScopeResult<Option<(Decimal, Decimal)>> {
    let Some(approved) = approved_bits
        .map(f64::from_bits)
        .and_then(decimal_from_approved_multiplier)
    else {
        return Ok(None);
    };
    let reported = chainlink_bigint_value_parse(multiplier)?;
    let difference = if reported > approved {
        reported.try_sub(approved)
    } else {
        approved.try_sub(reported)
    }
    .map_err(|_| ScopeError::MathOverflow)?;
    Ok(Some((approved, difference)))
}

/// Whether the multiplier a report carries is the one a resume approved. An entry with no
/// approval recorded matches nothing, and neither does a difference too large to scale.
fn report_multiplier_is_approved(
    current_multiplier: &BigInt,
    approved_bits: Option<u64>,
) -> ScopeResult<bool> {
    let Some((approved, difference)) = approved_and_difference(current_multiplier, approved_bits)?
    else {
        return Ok(false);
    };
    let Ok(scaled_difference) =
        difference.try_mul(Decimal::from(APPROVED_MULTIPLIER_TOLERANCE_DENOMINATOR))
    else {
        return Ok(false);
    };
    Ok(scaled_difference <= approved)
}

/// Whether the multiplier a report carries is within `daily_auto_approval_bps` of the approved
/// one. False when the threshold is zero, no approval is recorded, or the values are too large to
/// scale.
fn report_multiplier_is_auto_approved(
    multiplier: &BigInt,
    approved_bits: Option<u64>,
    daily_auto_approval_bps: u16,
) -> ScopeResult<bool> {
    let Some((approved, difference)) = approved_and_difference(multiplier, approved_bits)? else {
        return Ok(false);
    };
    // After the parse, so a malformed multiplier is rejected whatever the threshold.
    if daily_auto_approval_bps == 0 {
        return Ok(false);
    }
    let (Ok(scaled_difference), Ok(allowed_difference)) = (
        difference.try_mul(Decimal::from(u64::from(FULL_BPS))),
        approved.try_mul(Decimal::from(u64::from(daily_auto_approval_bps))),
    ) else {
        return Ok(false);
    };
    Ok(scaled_difference <= allowed_difference)
}

/// Whether the multiplier a report carries may be published against `approved_bits`: the same
/// value (within the tolerance of `APPROVED_MULTIPLIER_TOLERANCE_DENOMINATOR`), which is what lets
/// an unchanged multiplier through at a zero threshold, or one within `daily_auto_approval_bps`
/// of it.
fn report_multiplier_is_accepted(
    multiplier: &BigInt,
    approved_bits: u64,
    daily_auto_approval_bps: u16,
) -> ScopeResult<bool> {
    Ok(
        report_multiplier_is_approved(multiplier, Some(approved_bits))?
            || report_multiplier_is_auto_approved(
                multiplier,
                Some(approved_bits),
                daily_auto_approval_bps,
            )?,
    )
}

fn chainlink_bigint_value_parse(value: &BigInt) -> ScopeResult<Decimal> {
    // One of the BigInt values in the Chainlink report is the price,
    // which has 18 decimals like `Decimal`
    let (sign, bytes) = value.to_bytes_le();
    if sign == num_bigint::Sign::Minus {
        warn!("Chainlink provided a non supported negative BigInt value");
        return Err(ScopeError::PriceNotValid);
    }
    if bytes.len() > 24 {
        warn!("Chainlink provided a BigInt value not fitting in 192 bits");
        return Err(ScopeError::PriceNotValid);
    }
    let scaled_value = U192::from_little_endian(&bytes);
    Ok(Decimal(scaled_value))
}

pub(super) mod cfg_data {
    use anchor_lang::prelude::*;

    use super::MarketStatusBehavior;

    #[derive(Clone, Copy, Debug, AnchorSerialize, AnchorDeserialize)]
    pub struct V3 {
        pub confidence_factor: u32,
    }

    impl V3 {
        pub fn from_generic_data(data: &[u8; 20]) -> Result<V3> {
            let mut buff: &[u8] = &data[..];
            AnchorDeserialize::deserialize(&mut buff).map_err(Into::into)
        }
    }

    #[derive(Clone, Copy, Debug, AnchorSerialize, AnchorDeserialize)]
    pub struct V8 {
        pub market_status_behavior: MarketStatusBehavior,
    }

    impl V8 {
        pub fn from_generic_data(data: &[u8; 20]) -> Result<V8> {
            let mut buff: &[u8] = &data[..];
            let market_status_behavior: MarketStatusBehavior =
                AnchorDeserialize::deserialize(&mut buff)?;
            Ok(V8 {
                market_status_behavior,
            })
        }
    }
}

pub mod chainlink_streams_itf {
    use anchor_lang::{
        prelude::*,
        solana_program::{
            instruction::{AccountMeta, Instruction},
            pubkey::Pubkey,
        },
    };
    use solana_program::pubkey;

    #[cfg(not(feature = "devnet"))]
    pub const ACCESS_CONTROLLER_PUBKEY: Pubkey =
        pubkey!("7mSn5MoBjyRLKoJShgkep8J17ueGG8rYioVAiSg5YWMF");

    #[cfg(feature = "devnet")]
    pub const ACCESS_CONTROLLER_PUBKEY: Pubkey =
        pubkey!("2k3DsgwBoqrnvXKVvd7jX7aptNxdcRBdcd5HkYsGgbrb");

    pub const VERIFIER_CONFIG_PUBKEY: Pubkey =
        pubkey!("HJR45sRiFdGncL69HVzRK4HLS2SXcVW3KeTPkp2aFmWC");

    pub const VERIFIER_PROGRAM_ID: Pubkey = pubkey!("Gt9S41PtjR58CbG9JhJ3J6vxesqrNAswbWYbLNTMZA3c");

    pub const VERIFY_DISCRIMINATOR: [u8; 8] = [133, 161, 141, 48, 120, 198, 88, 150];

    #[derive(AnchorDeserialize, AnchorSerialize)]
    struct VerifyParams {
        signed_report: Vec<u8>,
    }

    /// Creates a verify instruction.
    ///
    /// # Parameters:
    ///
    /// * `program_id` - The public key of the verifier program.
    /// * `verifier_account` - The public key of the verifier account. The function [`Self::get_verifier_config_pda`] can be used to calculate this.
    /// * `access_controller_account` - The public key of the access controller account.
    /// * `user` - The public key of the user - this account must be a signer
    /// * `report_config_account` - The public key of the report configuration account. The function [`Self::get_config_pda`] can be used to calculate this.
    /// * `signed_report` - The signed report data as a vector of bytes. Returned from data streams API/WS
    ///
    /// # Returns
    ///
    /// Returns an `Instruction` object that can be sent to the Solana runtime.
    pub fn verify(
        program_id: &Pubkey,
        verifier_account: &Pubkey,
        access_controller_account: &Pubkey,
        user: &Pubkey,
        report_config_account: &Pubkey,
        signed_report: Vec<u8>,
    ) -> Instruction {
        let accounts = vec![
            AccountMeta::new_readonly(*verifier_account, false),
            AccountMeta::new_readonly(*access_controller_account, false),
            AccountMeta::new_readonly(*user, true),
            AccountMeta::new_readonly(*report_config_account, false),
        ];

        // 8 bytes for discriminator
        // 4 bytes size of the length prefix for the signed_report vector
        let mut instruction_data = Vec::with_capacity(8 + 4 + signed_report.len());
        instruction_data.extend_from_slice(&VERIFY_DISCRIMINATOR);

        let params = VerifyParams { signed_report };
        let param_data = borsh::to_vec(&params).unwrap();
        instruction_data.extend_from_slice(&param_data);

        Instruction {
            program_id: *program_id,
            accounts,
            data: instruction_data,
        }
    }

    /// Helper to compute the report config PDA account. This uses the first 32 bytes of the
    /// uncompressed report as the seed. This is validated within the verifier program
    pub fn get_config_pda(report: &[u8]) -> Pubkey {
        Pubkey::find_program_address(&[&report[..32]], &VERIFIER_PROGRAM_ID).0
    }
}
