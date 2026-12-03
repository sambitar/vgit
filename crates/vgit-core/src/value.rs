use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// A deterministic, adapter-neutral property value.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Color(String),
    List(Vec<PropValue>),
    Map(BTreeMap<String, PropValue>),
}

impl PropValue {
    pub fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }

    pub fn color(value: impl Into<String>) -> Self {
        Self::Color(value.into())
    }

    pub fn list(values: impl IntoIterator<Item = PropValue>) -> Self {
        Self::List(values.into_iter().collect())
    }

    pub fn map(values: impl IntoIterator<Item = (String, PropValue)>) -> Self {
        Self::Map(values.into_iter().collect())
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Color(_) => "color",
            Self::List(_) => "list",
            Self::Map(_) => "map",
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) | Self::Color(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[PropValue]> {
        match self {
            Self::List(values) => Some(values),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&BTreeMap<String, PropValue>> {
        match self {
            Self::Map(values) => Some(values),
            _ => None,
        }
    }

    /// Rejects values that cannot be represented deterministically as JSON.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Number(value) if !value.is_finite() => Err(Error::InvalidGraph(
                "numeric property values must be finite".to_owned(),
            )),
            Self::List(values) => {
                for value in values {
                    value.validate()?;
                }
                Ok(())
            }
            Self::Map(values) => {
                for value in values.values() {
                    value.validate()?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl From<bool> for PropValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<f64> for PropValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<i64> for PropValue {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

impl From<u32> for PropValue {
    fn from(value: u32) -> Self {
        Self::Number(value as f64)
    }
}

impl From<&str> for PropValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for PropValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_values_validate() {
        let value = PropValue::map([(
            "items".to_owned(),
            PropValue::list([PropValue::Number(1.0), PropValue::Null]),
        )]);
        assert!(value.validate().is_ok());

        let bad = PropValue::List(vec![PropValue::Number(f64::NAN)]);
        assert!(bad.validate().is_err());
    }
}
