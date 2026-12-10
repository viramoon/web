use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarketEventKind {
    EquityClosed,
    EquityEarlyClose,
    BondClosedEquitiesOpen,
    DstStart,
    DstEnd,
    DstReminder,
    OptionsExpiry,
    QuarterlyWitching,
    VixExpiry,
    Funding,
    SessionOpen,
    EuropeCloseOverlap,
    MarketOnClose,
    SessionClose,
    ExtendedClose,
    QuarterEnd,
    YearEnd,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarketEventScope {
    UsEquities,
    UsBonds,
    UsOptions,
    UsMarkets,
    Vix,
    HyperliquidPerp,
    BinanceStylePerp,
    Global,
    Issuer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarketEventStatus {
    Official,
    RuleDerived,
    Unverified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MarketEventImpact {
    High,
    Medium,
    Low,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct MarketEventSource {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub(crate) struct MarketEvent {
    /// Stable within an event source. Clients treat the identifier as opaque.
    pub(crate) id: String,
    pub(crate) kind: MarketEventKind,
    pub(crate) scope: MarketEventScope,
    pub(crate) title: String,
    pub(crate) starts_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ends_at: Option<DateTime<Utc>>,
    /// IANA timezone of the event's source schedule.
    pub(crate) timezone: String,
    pub(crate) status: MarketEventStatus,
    pub(crate) impact: MarketEventImpact,
    /// Canonical ticker identifiers. An empty list represents market-wide scope.
    pub(crate) symbols: Vec<String>,
    pub(crate) source: MarketEventSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) retrieved_at: Option<DateTime<Utc>>,
}
