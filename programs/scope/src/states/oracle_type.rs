use anchor_lang::prelude::*;
use num_enum::{IntoPrimitive, TryFromPrimitive};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use super::oracle_twaps::EmaType;
use crate::errors::{ScopeError, ScopeResult};

#[derive(
    Default,
    AnchorSerialize,
    AnchorDeserialize,
    IntoPrimitive,
    TryFromPrimitive,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Debug,
)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[borsh(use_discriminant = false)]
#[repr(u8)]
pub enum OracleType {
    /// Deprecated (formerly Pyth)
    // Do not remove - breaks the typescript idl codegen
    #[default]
    Unused = 0,
    /// Deprecated (formerly SwitchboardV1)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder1 = 1,
    /// Deprecated (formerly SwitchboardV2)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder2 = 2,
    /// Deprecated (formerly YiToken)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder3 = 3,
    /// Deprecated (formerly CToken/Solend tokens)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder4 = 4,
    /// SPL Stake Pool token (giving the stake rate in SOL):
    /// This oracle type provide a reference and is not meant to be used directly
    /// to get the value of the token because of different limitations:
    /// - The stake rate is only updated once per epoch and can be delayed by one hour after a new epoch.
    /// - The stake rate does not take into account the fees that applies on staking or unstaking.
    /// - Unstaking is not immediate and the market price is often lower than the "stake price".
    SplStake = 5,
    /// Deprecated (formerly KToken)
    // Do not remove - breaks persisted account and IDL compatibility
    DeprecatedPlaceholder8 = 6,
    /// Deprecated (formerly PythEMA)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder5 = 7,
    /// MSOL Stake Pool token
    /// This oracle type provide a reference and is not meant to be used directly
    /// to get the value of the token because of different limitations:
    /// - The stake rate is only updated once per epoch.
    /// - The stake rate does not take into account the fees that applies on staking or unstaking.
    /// - Unstaking is not immediate and the market price is often lower than the "stake price".
    MsolStake = 8,
    /// Deprecated (formerly KTokenToTokenA)
    // Do not remove - breaks persisted account and IDL compatibility
    DeprecatedPlaceholder9 = 9,
    /// Deprecated (formerly KTokenToTokenB)
    // Do not remove - breaks persisted account and IDL compatibility
    DeprecatedPlaceholder10 = 10,
    /// Jupiter's perpetual LP tokens
    /// This oracle type provide a reference and is not meant to be used directly because
    /// the price is just fetched from the Jupiter's pool and can be stalled.
    JupiterLpFetch = 11,
    /// Scope twap of 1h (also see [`ScopeTwap8h`] and [`ScopeTwap24h`] below)
    ScopeTwap1h = 12,
    /// Orca's whirlpool price (CLMM) A to B
    OrcaWhirlpoolAtoB = 13,
    /// Orca's whirlpool price (CLMM) B to A
    OrcaWhirlpoolBtoA = 14,
    /// Raydium's AMM v3 price (CLMM) A to B
    RaydiumAmmV3AtoB = 15,
    /// Raydium's AMM v3 price (CLMM) B to A
    RaydiumAmmV3BtoA = 16,
    /// Deprecated (formerly JupiterLpCompute)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder6 = 17,
    /// Meteora's DLMM A to B
    MeteoraDlmmAtoB = 18,
    /// Meteora's DLMM B to A
    MeteoraDlmmBtoA = 19,
    /// Deprecated (formerly JupiterLpScope)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder7 = 20,
    /// Deprecated (formerly Pyth Pull)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder12 = 21,
    /// Deprecated (formerly Pyth Pull EMA)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder13 = 22,
    /// Fixed price oracle
    FixedPrice = 23,
    /// Deprecated (formerly SwitchboardOnDemand)
    // Do not remove - breaks the typescript idl codegen
    DeprecatedPlaceholder11 = 24,
    /// Jito restaking tokens
    JitoRestaking = 25,
    /// Chainlink oracles
    Chainlink = 26,
    /// Discount oracle, compute the price with a linear discount rate until a maturity date
    /// After maturity date the price is set to 1
    DiscountToMaturity = 27,
    /// Keeps track of a few prices and makes sure they are recent enough and they are in sync,
    /// ie. they don't diverge more than a specified limit
    MostRecentOf = 28,
    /// Pyth Lazer oracle
    PythLazer = 29,
    /// RedStone price oracle
    RedStone = 30,
    /// Adrena's perpetual LP token price
    AdrenaLp = 31,
    /// Securitize sacred price oracle
    Securitize = 32,
    /// Keeps track of a source price, capping and/or flooring to given source prices
    CappedFloored = 33,
    /// Chainlink xStocks oracle
    ChainlinkRWA = 34,
    /// Chainlink NAV oracle
    ChainlinkNAV = 35,
    /// Flashtrade's perpetual LP token price
    ///
    /// When using this price and setting a max age, care has to be taken that the max age
    /// of the source oracles is not the price's timestamp, and thus `max_age` needs
    /// to be set 10s lower than the intended target on the usage side to ensure the same liveliness.
    FlashtradeLp = 36,
    /// Chainlink xStocks oracle
    ChainlinkX = 37,
    /// Chainlink exchange rate oracle
    ChainlinkExchangeRate = 38,
    /// Keeps track of multiple source prices making sure they are recent enough and they don't
    /// diverge more than a specified limit, while also applying a cap price
    CappedMostRecentOf = 39,
    ScopeTwap8h = 40,
    ScopeTwap24h = 41,
    ScopeTwap7d = 42,
    /// Multiplies prices from multiple source entries together.
    /// Uses the oldest timestamp/slot among the sources.
    MultiplicationChain = 43,
    /// SPL token account balance oracle
    /// Returns the token balance from an SPL token account
    /// The balance is expressed as a "UI amount": value / 10^exp
    SplBalance = 44,
    /// Staked SOL account balance oracle
    /// Returns the delegation stake from a stake account
    StakedSolBalance = 45,
    /// SPL mint total supply oracle
    /// Returns the current total minted supply from an SPL mint account
    TotalMintSupply = 46,
    /// Conditional oracle: evaluates a configurable predicate over 1-3 source prices
    /// and returns 1 (true) or 0 (false). Supported conditions include pairwise
    /// comparisons (Gt, Gte, Lt, Lte, Eq, Neq), absolute range checks
    /// (WithinRangeAbs, OutsideRangeAbs), proportional tolerance checks
    /// (WithinRangeBps, OutsideRangeBps), and a single-source NonZero check.
    Conditional = 47,
    /// Pyth Lazer EMA oracle
    PythLazerEMA = 48,
    /// Klend cToken exchange rate (cToken -> underlying token ratio via CPI)
    KlendCTokenExchangeRate = 49,
    /// The effective multiplier of a Token-2022 mint's `ScaledUiAmount` extension
    Token2022Multiplier = 50,
    /// Canary median oracle. Mapping is a Canary `PriceFeed`; refresh CPIs `get_price`.
    Canary = 51,
    /// Exponent tranching LP price (per-LP net asset value via CPI)
    ExponentTranching = 52,
    /// Canary breaker feed, 0 (paused) or 1 (enabled). Mapping and refresh are those of
    /// `Canary`, and refresh also requires exactly 0 or 1 at exp 0. Used in a
    /// `MultiplicationChain`, or as a ref price for an entry priced near 1.
    CanaryBreakers = 53,
}

impl OracleType {
    /// Whether this value is a compatibility tombstone for a retired oracle provider.
    pub const fn is_deprecated_placeholder(self) -> bool {
        matches!(
            self,
            OracleType::DeprecatedPlaceholder1
                | OracleType::DeprecatedPlaceholder2
                | OracleType::DeprecatedPlaceholder3
                | OracleType::DeprecatedPlaceholder4
                | OracleType::DeprecatedPlaceholder5
                | OracleType::DeprecatedPlaceholder6
                | OracleType::DeprecatedPlaceholder7
                | OracleType::DeprecatedPlaceholder8
                | OracleType::DeprecatedPlaceholder9
                | OracleType::DeprecatedPlaceholder10
                | OracleType::DeprecatedPlaceholder11
                | OracleType::DeprecatedPlaceholder12
                | OracleType::DeprecatedPlaceholder13
        )
    }

    /// Whether this oracle type can legitimately report a zero value.
    pub fn allows_zero_price(self) -> bool {
        matches!(
            self,
            OracleType::FixedPrice
                | OracleType::MultiplicationChain
                | OracleType::SplBalance
                | OracleType::StakedSolBalance
                | OracleType::TotalMintSupply
                | OracleType::Conditional
                | OracleType::ExponentTranching
                | OracleType::CanaryBreakers
        )
    }

    pub fn is_twap(self) -> bool {
        matches!(
            self,
            OracleType::ScopeTwap1h
                | OracleType::ScopeTwap8h
                | OracleType::ScopeTwap24h
                | OracleType::ScopeTwap7d
        )
    }

    pub fn to_ema_type(&self) -> ScopeResult<EmaType> {
        match self {
            OracleType::ScopeTwap1h => Ok(EmaType::Ema1h),
            OracleType::ScopeTwap8h => Ok(EmaType::Ema8h),
            OracleType::ScopeTwap24h => Ok(EmaType::Ema24h),
            OracleType::ScopeTwap7d => Ok(EmaType::Ema7d),
            _ => Err(ScopeError::InvalidConversionToEmaTypeForOracleType),
        }
    }

    pub fn is_pyth_lazer_provider(self) -> bool {
        matches!(self, OracleType::PythLazer)
    }

    pub fn is_chainlink_provider(self) -> bool {
        match self {
            OracleType::Chainlink
            | OracleType::ChainlinkRWA
            | OracleType::ChainlinkNAV
            | OracleType::ChainlinkX
            | OracleType::ChainlinkExchangeRate => true,

            OracleType::Unused
            | OracleType::DeprecatedPlaceholder1
            | OracleType::DeprecatedPlaceholder2
            | OracleType::DeprecatedPlaceholder3
            | OracleType::DeprecatedPlaceholder4
            | OracleType::DeprecatedPlaceholder5
            | OracleType::DeprecatedPlaceholder6
            | OracleType::DeprecatedPlaceholder7
            | OracleType::DeprecatedPlaceholder12
            | OracleType::DeprecatedPlaceholder13
            | OracleType::SplStake
            | OracleType::DeprecatedPlaceholder8
            | OracleType::MsolStake
            | OracleType::DeprecatedPlaceholder9
            | OracleType::DeprecatedPlaceholder10
            | OracleType::JupiterLpFetch
            | OracleType::ScopeTwap1h
            | OracleType::ScopeTwap8h
            | OracleType::ScopeTwap24h
            | OracleType::ScopeTwap7d
            | OracleType::OrcaWhirlpoolAtoB
            | OracleType::OrcaWhirlpoolBtoA
            | OracleType::RaydiumAmmV3AtoB
            | OracleType::RaydiumAmmV3BtoA
            | OracleType::MeteoraDlmmAtoB
            | OracleType::MeteoraDlmmBtoA
            | OracleType::FixedPrice
            | OracleType::DeprecatedPlaceholder11
            | OracleType::JitoRestaking
            | OracleType::DiscountToMaturity
            | OracleType::MostRecentOf
            | OracleType::PythLazer
            | OracleType::RedStone
            | OracleType::AdrenaLp
            | OracleType::Securitize
            | OracleType::CappedFloored
            | OracleType::FlashtradeLp
            | OracleType::CappedMostRecentOf
            | OracleType::MultiplicationChain
            | OracleType::SplBalance
            | OracleType::StakedSolBalance
            | OracleType::TotalMintSupply
            | OracleType::Conditional
            | OracleType::PythLazerEMA
            | OracleType::KlendCTokenExchangeRate
            | OracleType::Token2022Multiplier
            | OracleType::Canary
            | OracleType::ExponentTranching
            | OracleType::CanaryBreakers => false,
        }
    }

    /// Whether a refresh of this type may only be followed, in its transaction, by refreshes of the
    /// same feed. A type is listed when its refresh runs code from a program its mapped account
    /// names: anyone can create a feed, and so choose that code.
    pub fn restricts_following_refreshes(self) -> bool {
        match self {
            OracleType::ExponentTranching => true,

            OracleType::Unused
            | OracleType::DeprecatedPlaceholder1
            | OracleType::DeprecatedPlaceholder2
            | OracleType::DeprecatedPlaceholder3
            | OracleType::DeprecatedPlaceholder4
            | OracleType::DeprecatedPlaceholder5
            | OracleType::DeprecatedPlaceholder6
            | OracleType::DeprecatedPlaceholder7
            | OracleType::DeprecatedPlaceholder8
            | OracleType::DeprecatedPlaceholder9
            | OracleType::DeprecatedPlaceholder10
            | OracleType::DeprecatedPlaceholder11
            | OracleType::DeprecatedPlaceholder12
            | OracleType::DeprecatedPlaceholder13
            | OracleType::OrcaWhirlpoolAtoB
            | OracleType::OrcaWhirlpoolBtoA
            | OracleType::RaydiumAmmV3AtoB
            | OracleType::RaydiumAmmV3BtoA
            | OracleType::MeteoraDlmmAtoB
            | OracleType::MeteoraDlmmBtoA
            | OracleType::TotalMintSupply
            | OracleType::SplBalance
            | OracleType::StakedSolBalance
            | OracleType::JupiterLpFetch
            | OracleType::AdrenaLp
            | OracleType::FlashtradeLp
            | OracleType::KlendCTokenExchangeRate
            | OracleType::SplStake
            | OracleType::MsolStake
            | OracleType::JitoRestaking
            | OracleType::Securitize
            | OracleType::Token2022Multiplier
            | OracleType::FixedPrice
            | OracleType::DiscountToMaturity
            | OracleType::ScopeTwap1h
            | OracleType::ScopeTwap8h
            | OracleType::ScopeTwap24h
            | OracleType::ScopeTwap7d
            | OracleType::MostRecentOf
            | OracleType::CappedMostRecentOf
            | OracleType::MultiplicationChain
            | OracleType::CappedFloored
            | OracleType::Conditional
            | OracleType::Chainlink
            | OracleType::ChainlinkRWA
            | OracleType::ChainlinkNAV
            | OracleType::ChainlinkX
            | OracleType::ChainlinkExchangeRate
            | OracleType::PythLazer
            | OracleType::PythLazerEMA
            | OracleType::RedStone
            | OracleType::Canary
            | OracleType::CanaryBreakers => false,
        }
    }
}
