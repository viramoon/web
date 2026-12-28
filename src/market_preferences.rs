//! Process-local market selection and subscription limit for the v1 administrator.

use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
    time::Duration,
};

use axum::{
    Extension, Json, Router,
    extract::{State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use finance_client::models::SubscriptionDemandState;
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, watch},
    time::{MissedTickBehavior, interval},
};
use utoipa::{OpenApi, ToSchema};

use crate::{
    AppState, ErrorBody, api_error, finance::Fault, market_types::InstrumentId, watchlists,
};

pub(crate) const DEPTH_FOCUS: &str = "/api/v1/market/depth-focus";
pub(crate) const SUBSCRIPTIONS: &str = "/api/v1/market/subscriptions";
const SUBSCRIPTION_LIMIT: usize = 8;
const RECONCILE_EVERY: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(crate) struct DemandUpdates {
    // Some(None) represents an outstanding clear rather than no edit.
    focus_pending: Option<Option<InstrumentId>>,
    readback_required: bool,
}

pub(crate) struct ForwardedDemand {
    state: Option<SubscriptionDemandState>,
    focus_rejected: bool,
}

impl ForwardedDemand {
    pub(crate) fn headers(&self) -> [(&'static str, HeaderValue); 1] {
        let value = match self.state {
            Some(SubscriptionDemandState::Enabled) => "enabled",
            Some(SubscriptionDemandState::Disabled) => "disabled",
            None => "local-only",
        };
        [(
            "x-finance-subscription-state",
            HeaderValue::from_static(value),
        )]
    }
}

/// Browser sessions and bearer requests share the single v1 administrator's allowance.
pub struct MarketPreferences {
    focus: RwLock<Option<InstrumentId>>,
    rejected_watchlist: RwLock<HashSet<String>>,
    slots: Arc<Semaphore>,
    // Interactive and background writes all read the latest union under this lock.
    pub(crate) demand_updates: Mutex<DemandUpdates>,
}

impl Default for MarketPreferences {
    fn default() -> Self {
        Self {
            focus: RwLock::new(None),
            rejected_watchlist: RwLock::new(HashSet::new()),
            slots: Arc::new(Semaphore::new(SUBSCRIPTION_LIMIT)),
            demand_updates: Mutex::new(DemandUpdates::default()),
        }
    }
}

impl MarketPreferences {
    pub(crate) fn focus(&self) -> Option<InstrumentId> {
        self.focus
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(crate) fn rejected_for(&self, ids: &[InstrumentId]) -> Option<Vec<InstrumentId>> {
        let rejected = self
            .rejected_watchlist
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ids = ids
            .iter()
            .filter(|id| rejected.contains(id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        (!ids.is_empty()).then_some(ids)
    }

    pub(crate) fn acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.slots).try_acquire_owned().ok()
    }

    pub(crate) async fn save_selection(
        &self,
        state: &AppState,
        updates: &mut DemandUpdates,
    ) -> Result<ForwardedDemand, Response> {
        if state.config.ops.managed() {
            // The host owns the production universe. This preference only
            // selects a view and never starts or stops an upstream feed.
            if let Some(focus) = updates.focus_pending.take() {
                *self.focus.write().unwrap_or_else(|p| p.into_inner()) = focus;
            }
            return Ok(ForwardedDemand {
                state: None,
                focus_rejected: false,
            });
        }
        let watchlist = watchlists::demand_ids(&state.db).await?;
        self.forward_demand(state, updates, watchlist).await
    }

    async fn forward_demand(
        &self,
        state: &AppState,
        updates: &mut DemandUpdates,
        watchlist: Vec<String>,
    ) -> Result<ForwardedDemand, Response> {
        let focus = updates
            .focus_pending
            .clone()
            .unwrap_or_else(|| self.focus());
        let focus_id = focus.as_ref().map(|id| id.as_str().to_owned());
        let confirmed = if updates.readback_required {
            let current = state
                .finance
                .get_subscription_demand()
                .await
                .map_err(IntoResponse::into_response)?;
            (current.state == SubscriptionDemandState::Enabled
                && current.demand.watchlist == watchlist
                && current.demand.depth_focus == focus_id)
                .then_some(current)
        } else {
            None
        };
        let (result, partial) = match confirmed {
            Some(current) => (current, false),
            None => {
                // Cancellation may occur after the request is written to the socket.
                updates.readback_required = true;
                state
                    .finance
                    .put_subscription_demand(watchlist.clone(), focus_id.clone())
                    .await
                    .map_err(|fault| {
                        updates.readback_required = fault.status == StatusCode::GATEWAY_TIMEOUT;
                        fault.into_response()
                    })?
            }
        };
        let invalid = || Fault::invalid_response().into_response();
        let (rejected_ids, focus_rejected) = match result.rejections {
            Some(rejections) if partial => (rejections.watchlist, rejections.depth_focus),
            None if !partial => (vec![], false),
            _ => return Err(invalid()),
        };
        let mut rejected = HashSet::new();
        for id in rejected_ids {
            if watchlist.binary_search(&id).is_err() || !rejected.insert(id) {
                return Err(invalid());
            }
        }
        if focus_rejected && focus.is_none() {
            return Err(invalid());
        }
        let reported_focus = match result.state {
            SubscriptionDemandState::Enabled => {
                if result
                    .demand
                    .watchlist
                    .iter()
                    .ne(watchlist.iter().filter(|id| !rejected.contains(*id)))
                    || (!focus_rejected && result.demand.depth_focus != focus_id)
                {
                    return Err(invalid());
                }
                result
                    .demand
                    .depth_focus
                    .map(|id| InstrumentId::parse(id).ok_or_else(Fault::invalid_response))
                    .transpose()
                    .map_err(IntoResponse::into_response)?
            }
            SubscriptionDemandState::Disabled => {
                if !result.demand.watchlist.is_empty() || result.demand.depth_focus.is_some() {
                    return Err(invalid());
                }
                focus.filter(|_| !focus_rejected)
            }
        };
        let confirmed_focus = if focus_rejected && updates.focus_pending.is_some() {
            self.focus()
        } else {
            reported_focus
        };
        *self
            .focus
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = confirmed_focus;
        *self
            .rejected_watchlist
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = rejected;
        updates.focus_pending = None;
        updates.readback_required = false;
        Ok(ForwardedDemand {
            state: Some(result.state),
            focus_rejected,
        })
    }

    pub(crate) async fn reconcile(&self, state: AppState, mut shutdown: watch::Receiver<bool>) {
        if state.config.ops.managed() {
            return;
        }
        let mut ticks = interval(RECONCILE_EVERY);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.wait_for(|stopped| *stopped) => return,
                _ = async {
                    ticks.tick().await;
                    if !state.db.status().ok {
                        return;
                    }
                    let mut updates = self.demand_updates.lock().await;
                    let Ok(Ok(watchlist)) = crate::database::background_query(
                        watchlists::demand_ids(&state.db),
                    ).await else { return };
                    // Reassert empty demand too, so a restarted web can clear a stale remote focus.
                    let _ = self.forward_demand(&state, &mut updates, watchlist).await;
                } => {}
            }
        }
    }

    fn quota(&self) -> SubscriptionQuota {
        let available = self.slots.available_permits();
        SubscriptionQuota {
            limit: SUBSCRIPTION_LIMIT,
            active: SUBSCRIPTION_LIMIT - available,
            available,
        }
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum DepthFocus {
    Set { instrument_id: InstrumentId },
    Clear,
}

#[derive(Serialize, ToSchema)]
struct FocusSelection {
    #[schema(required)]
    instrument_id: Option<InstrumentId>,
}

#[derive(Serialize, ToSchema)]
struct SubscriptionQuota {
    limit: usize,
    active: usize,
    available: usize,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum FinanceLineState {
    FinanceContractPending,
}

#[derive(Serialize, ToSchema)]
struct Subscriptions {
    /// Allocated market subscriptions in this web process.
    web: SubscriptionQuota,
    /// Legacy W2a marker. Read the broker budget at /api/v1/market/subscriptions/budget.
    finance_lines: FinanceLineState,
}

#[utoipa::path(get, path = "/api/v1/market/depth-focus", operation_id = "getMarketDepthFocus",
    security(("adminSession" = []), ("adminBearer" = [])),
    responses((status = 200, body = FocusSelection), (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody), (status = 429, body = ErrorBody)))]
async fn get_focus(
    Extension(preferences): Extension<Arc<MarketPreferences>>,
) -> Json<FocusSelection> {
    Json(FocusSelection {
        instrument_id: preferences.focus(),
    })
}

#[utoipa::path(put, path = "/api/v1/market/depth-focus", operation_id = "setMarketDepthFocus",
    description = "Confirms an eligible focus separately from watchlist rejections. A rejected focus leaves the previous selection in place.",
    params(("X-CSRF-Token" = Option<String>, Header, description = "Required for browser sessions")),
    request_body = DepthFocus, security(("adminSession" = []), ("adminBearer" = [])),
    responses((status = 200, body = FocusSelection,
        headers(("X-Finance-Subscription-State" = String, description = "Managed deployments return local-only. Standalone Finance collection returns enabled or disabled."))),
        (status = 400, body = ErrorBody),
        (status = 401, body = ErrorBody), (status = 403, body = ErrorBody),
        (status = 413, body = ErrorBody), (status = 429, body = ErrorBody),
        (status = 502, body = ErrorBody), (status = 503, body = ErrorBody),
        (status = 504, body = ErrorBody)))]
async fn put_focus(
    State(state): State<AppState>,
    Extension(preferences): Extension<Arc<MarketPreferences>>,
    request: Result<Json<DepthFocus>, JsonRejection>,
) -> Result<impl IntoResponse, Response> {
    let Json(request) = request.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                "Request body is too large",
            )
        } else {
            api_error(
                StatusCode::BAD_REQUEST,
                "invalid_market_request",
                "Invalid depth focus request",
            )
        }
    })?;
    let mut updates = preferences.demand_updates.lock().await;
    let previous_pending = updates.focus_pending.replace(match request {
        DepthFocus::Set { instrument_id } => Some(instrument_id),
        DepthFocus::Clear => None,
    });
    let forwarded = preferences
        .save_selection(&state, &mut updates)
        .await
        .inspect_err(|response| {
            if response.status() == StatusCode::BAD_REQUEST {
                updates.focus_pending = previous_pending;
            }
        })?;
    if forwarded.focus_rejected {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "unsupported_depth_focus",
            "The selected instrument cannot be used for depth focus",
        ));
    }
    Ok((
        forwarded.headers(),
        Json(FocusSelection {
            instrument_id: preferences.focus(),
        }),
    ))
}

#[utoipa::path(get, path = "/api/v1/market/subscriptions", operation_id = "marketSubscriptions",
    security(("adminSession" = []), ("adminBearer" = [])),
    responses((status = 200, body = Subscriptions), (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody), (status = 429, body = ErrorBody)))]
async fn subscriptions(
    Extension(preferences): Extension<Arc<MarketPreferences>>,
) -> Json<Subscriptions> {
    Json(Subscriptions {
        web: preferences.quota(),
        finance_lines: FinanceLineState::FinanceContractPending,
    })
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route(DEPTH_FOCUS, get(get_focus).put(put_focus))
        .route(SUBSCRIPTIONS, get(subscriptions))
}

#[derive(OpenApi)]
#[openapi(
    paths(get_focus, put_focus, subscriptions),
    components(schemas(
        DepthFocus,
        FocusSelection,
        SubscriptionQuota,
        FinanceLineState,
        Subscriptions,
    ))
)]
pub(crate) struct MarketPreferencesApi;
