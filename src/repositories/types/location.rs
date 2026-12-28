// SPDX-License-Identifier: GPL-3.0-only
use serde::{Deserialize, Serialize, de};
use std::{fmt::Display, path::PathBuf, str::FromStr};
use url::Url;

use crate::repositories::error::RepositoryError;

/// Represents locations in different ways.
#[derive(Clone, Debug)]
pub enum Location {
    Url(Url),
    Path(PathLocation),
}

#[derive(Clone, Debug, PartialOrd, Ord, PartialEq, Eq, Hash)]
pub struct PathLocation {
    path: Vec<String>,
}

impl<'de> Deserialize<'de> for Location {
    /// Deserializes the `String` into a `Location`.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let string: String = de::Deserialize::deserialize(deserializer)?;

        Self::from_str(&string).map_err(de::Error::custom)
    }
}

impl Serialize for Location {
    /// Serializes the `Location` into a string.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_str(&self.to_string())
    }
}

impl Display for Location {
    /// Formats the `Location` based on its type.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Location::Url(url) => write!(f, "{url}")?,
            Location::Path(path) => write!(f, "{path}")?,
        }

        Ok(())
    }
}

impl FromStr for Location {
    type Err = RepositoryError;

    fn from_str(location_string: &str) -> Result<Self, Self::Err> {
        if location_string.starts_with("http://") || location_string.starts_with("https://") {
            return Ok(Location::Url(Url::parse(location_string)?));
        }

        Ok(Location::Path(PathLocation::from_str(location_string)?))
    }
}

impl PathLocation {
    /// Converts the `PathLocation` into a `PathBuf`.
    pub fn to_pathbuf(&self) -> PathBuf {
        PathBuf::from_iter(self.path.clone())
    }

    /// Returns the path components.
    pub fn get_path_components(&self) -> &Vec<String> {
        &self.path
    }
}

impl<'de> Deserialize<'de> for PathLocation {
    /// Deserializes a string into a `PathLocation`.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let string: String = de::Deserialize::deserialize(deserializer)?;

        Self::from_str(&string).map_err(de::Error::custom)
    }
}

impl Serialize for PathLocation {
    /// Serializes the `PathLocation` into a string.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.collect_str(&self.to_string())
    }
}

impl FromStr for PathLocation {
    type Err = RepositoryError;

    fn from_str(string: &str) -> Result<Self, Self::Err> {
        if string.is_empty() {
            return Err(RepositoryError::EmptyPathLocation);
        }

        if string.contains("\\") {
            return Err(RepositoryError::InvalidPathLocation {
                location: string.to_string(),
                msg: String::from("Backslashes are not allowed in path location"),
            });
        }

        Ok(Self {
            path: string.split("/").map(String::from).collect(),
        })
    }
}

impl Display for PathLocation {
    /// Formats the string with forward slashes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.path.join("/"))
    }
}
