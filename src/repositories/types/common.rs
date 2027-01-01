// SPDX-License-Identifier: GPL-3.0-only
use std::fmt::Display;

use jiff::{Span, Timestamp, ToSpan, tz::TimeZone};
use serde::{Deserialize, Serialize};

/// Represents a script identifier, holding the scripts name and a bool which specifies
/// if the script should be version specific.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(untagged)]
pub enum Script {
    NameOnly(String),
    Expanded {
        name: String,
        version_specific: bool,
    },
}

/// Represents the size of a file in bytes.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct FileSize(pub u32);

/// Represents a date in the metadata.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date(jiff::civil::Date);

/// Represents information about a package deprecation and disabling.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DeprecationInfo {
    pub deprecated_from: Date,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_from: Option<Date>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl DeprecationInfo {
    /// Gets the time limit outside of which deprecations are ignored.
    pub fn get_ignore_limit() -> Span {
        1.year()
    }

    /// Checks if the deprecation info should be ignored.
    pub fn should_ignore(&self) -> bool {
        self.deprecated_from > Date::now().add_span(Self::get_ignore_limit())
    }
}

impl Display for FileSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut unit = 0;
        let mut value: f64 = self.0.into();

        // Adjust unit and value to order of size
        while unit < Self::UNITS.len() && value > 1750.0 {
            unit += 1;
            value /= 1024.0;
        }

        // Show 2 decimal places and the correct unit
        write!(f, "{:.2} {}", value, Self::UNITS[unit])
    }
}

impl FileSize {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
}

impl Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.strftime("%Y-%m-%d"))
    }
}

impl Date {
    /// Gets the current date.
    pub fn now() -> Self {
        Self(Timestamp::now().to_zoned_datetime(TimeZone::UTC).date())
    }

    /// Adds the given span to the date.
    pub fn add_span(self, span: Span) -> Self {
        Self(self.0 + span)
    }
}
