//! Whitelisted diagnostics from the producer. They never expose fitted weights.
use super::{LabObjectRef, LabVenue, decimal, id, present, sha, text, version};
use crate::{research::evidence::Exact, strategy_lab::wire::exact};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct LabModel {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    object_ref: Option<LabObjectRef>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, min_items = 1, max_items = 1500)]
    loss_curve: Option<Vec<LabLoss>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, min_items = 1, max_items = 32)]
    feature_importance: Option<Vec<LabImportance>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, min_items = 1, max_items = 80)]
    calibration_bins: Option<Vec<LabCalibration>>,
    id: String,
    version: String,
    digest: String,
    architecture: String,
    venue: LabVenue,
    /// Huber loss on the validation sample. Passing is not execution approval.
    validation_loss: String,
    loss_limit: String,
    meets_threshold: bool,
    inputs: Vec<String>,
    outputs: Vec<LabOutput>,
    /// Research-only counterfactual roles. Never part of an active binding.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    effects: Vec<LabOutput>,
    /// Both fields are null for a research forecast with no strategy binding.
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    strategy_id: Option<String>,
    #[schema(required = true)]
    #[serde(deserialize_with = "Option::deserialize")]
    strategy_version: Option<String>,
    trained_through: NaiveDate,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabOutput {
    name: String,
    role: LabOutputRole,
    unit: String,
    horizon: u32,
    #[schema(required = true)]
    limit: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum LabOutputRole {
    Forecast,
    Score,
    Feature,
    RiskCap,
    RiskFilter,
}

pub(super) fn models(items: &[LabModel], study: bool) -> bool {
    items.len() <= 32
        && items.iter().all(|m| {
            let binding = match (&m.strategy_id, &m.strategy_version) {
                (Some(i), Some(v)) => {
                    m.effects.is_empty()
                        && id(i)
                        && text(i)
                        && version(v)
                        && text(v)
                        && m.outputs
                            .iter()
                            .all(|o| !matches!(o.role, LabOutputRole::Forecast))
                }
                (None, None) => {
                    study
                        && !m.outputs.is_empty()
                        && m.effects.len() <= m.outputs.len()
                        && m.effects.iter().all(|effect| {
                            let role = match effect.name.as_str() {
                                "volatility" => matches!(effect.role, LabOutputRole::RiskCap),
                                "drawdown" => matches!(effect.role, LabOutputRole::RiskFilter),
                                "forecast_return" => matches!(effect.role, LabOutputRole::Score),
                                _ => false,
                            };
                            role && m.effects.iter().filter(|e| e.name == effect.name).count() == 1
                                && effect.limit.as_deref().is_some_and(decimal)
                                && m.outputs.iter().any(|o| {
                                    o.name == effect.name
                                        && o.unit == effect.unit
                                        && o.horizon == effect.horizon
                                })
                        })
                        && m.outputs.iter().all(|o| {
                            matches!(o.role, LabOutputRole::Forecast)
                                && o.limit.is_none()
                                && (1..=64).contains(&o.horizon)
                        })
                }
                _ => false,
            };
            binding
                && id(&m.id)
                && text(&m.id)
                && text(&m.version)
                && m.object_ref
                    .as_ref()
                    .is_none_or(|r| r.matches("model_artifact", &m.id, &m.version, &m.digest))
                && m.diagnostics_valid()
                && version(&m.version)
                && sha(&m.digest)
                && text(&m.architecture)
                && exact(&m.validation_loss)
                    .zip(exact(&m.loss_limit))
                    .is_some_and(|(loss, limit)| {
                        loss >= Exact::ZERO
                            && limit >= Exact::ZERO
                            && (loss <= limit) == m.meets_threshold
                    })
                && m.inputs.len() <= 32
                && m.inputs.iter().all(|s| text(s))
                && m.outputs.len() <= 8
                && m.outputs.iter().all(|out| {
                    (1..=64).contains(&out.horizon)
                        && text(&out.name)
                        && text(&out.unit)
                        && out.limit.as_deref().is_none_or(decimal)
                })
        })
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabLoss {
    #[schema(minimum = 1, maximum = 9007199254740991u64)]
    epoch: u64,
    train_loss: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false)]
    validation_loss: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabImportance {
    feature: String,
    /// Signed change in out-of-sample absolute error after replacing one input.
    importance: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct LabCalibration {
    output: String,
    count: u32,
    predicted: String,
    observed: String,
}

fn calibrated(output: &str, x: Exact<'_>) -> bool {
    match output {
        "volatility" => x >= Exact::ZERO,
        "drawdown" => (Exact::ZERO..=Exact::ONE).contains(&x),
        "forecast_return" => x >= Exact::MINUS_ONE,
        _ => true,
    }
}

impl LabModel {
    fn diagnostics_valid(&self) -> bool {
        let loss = |s: &str| exact(s).is_some_and(|v| v >= Exact::ZERO);
        if let Some(points) = &self.loss_curve
            && (!(1..=1500).contains(&points.len())
                || points.windows(2).any(|p| p[0].epoch >= p[1].epoch)
                || !points.iter().all(|p| {
                    (1..(1 << 53)).contains(&p.epoch)
                        && loss(&p.train_loss)
                        && p.validation_loss.as_deref().is_none_or(loss)
                })
                || points
                    .last()
                    .and_then(|p| p.validation_loss.as_ref())
                    .is_some_and(|v| *v != self.validation_loss))
        {
            return false;
        }
        let mut seen = HashSet::new();
        if let Some(items) = &self.feature_importance
            && (!(1..=32).contains(&items.len())
                || !items.iter().all(|p| {
                    self.inputs.contains(&p.feature)
                        && seen.insert(&p.feature)
                        && exact(&p.importance).is_some()
                }))
        {
            return false;
        }
        let Some(bins) = &self.calibration_bins else {
            return true;
        };
        let mut last = HashMap::new();
        (1..=80).contains(&bins.len())
            && bins.iter().all(|p| {
                let (Some(predicted), Some(observed)) = (exact(&p.predicted), exact(&p.observed))
                else {
                    return false;
                };
                let (prior, count) = last.entry(&p.output).or_insert((None, 0u64));
                *count += u64::from(p.count);
                self.outputs.iter().any(|o| o.name == p.output)
                    && p.count > 0
                    && *count <= 500_000
                    && calibrated(&p.output, predicted)
                    && calibrated(&p.output, observed)
                    && prior.replace(predicted).is_none_or(|v| predicted > v)
            })
    }
}
