//! Service Desk request field, label, and choice conversion helpers.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::config::EscalationConfig;
use crate::sd::{Request, RequestTypeField};

pub fn effective_threshold_days(config: &EscalationConfig, request: &Request) -> u32 {
    let mut matched = Vec::new();
    if let Some(label) = request.field_label("customfield_10202")
        && let Some(days) = lookup_case_insensitive(&config.threshold_days_by_impact, &label)
    {
        matched.push(*days);
    }
    if let Some(label) = request.field_label("customfield_10208")
        && let Some(days) = lookup_case_insensitive(&config.threshold_days_by_urgency, &label)
    {
        matched.push(*days);
    }
    matched.into_iter().min().unwrap_or(config.threshold_days)
}

pub(crate) fn is_low_impact(request: &Request) -> bool {
    request
        .field_label("customfield_10202")
        .map(|label| label.eq_ignore_ascii_case("Low"))
        .unwrap_or(false)
}

pub(crate) fn lookup_case_insensitive<'a>(
    map: &'a BTreeMap<String, u32>,
    key: &str,
) -> Option<&'a u32> {
    map.iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
}

pub(crate) fn upgrade_label(map: &BTreeMap<String, String>, label: Option<&str>) -> Option<String> {
    let label = label?;
    map.iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(label))
        .map(|(_, target)| target.clone())
        .or_else(|| Some(label.to_owned()))
}

pub(crate) fn choice_id(
    metadata: &[RequestTypeField],
    field_id: &str,
    label: &str,
) -> Result<String> {
    let field = metadata
        .iter()
        .find(|field| field.field_id == field_id)
        .with_context(|| format!("missing field metadata for {field_id}"))?;
    field
        .valid_values
        .iter()
        .find(|choice| choice.label.eq_ignore_ascii_case(label))
        .map(|choice| choice.value.clone())
        .with_context(|| format!("missing choice {label} for {field_id}"))
}

pub(crate) fn convert_field_value(value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            let converted: Vec<Value> = items
                .iter()
                .filter_map(|item| {
                    item.get("id")
                        .and_then(Value::as_str)
                        .map(|id| json!({"id": id}))
                        .or_else(|| {
                            if (item.is_object() && item.get("id").is_none())
                                || matches!(
                                    item,
                                    Value::String(_) | Value::Number(_) | Value::Bool(_)
                                )
                            {
                                Some(item.clone())
                            } else {
                                None
                            }
                        })
                })
                .collect();
            if converted.is_empty() {
                Value::Null
            } else {
                Value::Array(converted)
            }
        }
        Value::Object(map) => match map.get("id").and_then(Value::as_str) {
            Some(id) => json!({"id": id}),
            None => value.clone(),
        },
        _ => value.clone(),
    }
}
