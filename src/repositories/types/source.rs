// SPDX-License-Identifier: GPL-3.0-only
use std::{collections::HashMap, ops::Not};

use serde::{Deserialize, Deserializer, Serialize, de};
use url::Url;

use crate::repositories::types::{Checksum, FileSize, Location};

/// Represents a source, holding a URL and mirror URLs to the source code of a package.
/// Also has a checksum to check the validity of the received source code.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Source {
    pub url: Location,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(serialize_with = "serialize_urls", deserialize_with = "deserialize_urls")]
    pub mirrors: Vec<Url>,
    pub checksum: Checksum,
    pub size: FileSize,

    #[serde(default, skip_serializing_if = "<&bool>::not")]
    pub skip_unpack: bool,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub license_exclude: Vec<String>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub license_include: Vec<String>,
    pub apply_patches_in: Option<String>,

    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[serde(deserialize_with = "Source::deserialize_patches")]
    pub patches: HashMap<u32, Patch>,
}

/// Wrapper to differentiate between Single and Named sources in the metadata files.
#[derive(Serialize, Clone, Debug)]
#[serde(untagged)]
pub enum Sources {
    Single(Source),
    Named(HashMap<String, Source>),
}

/// Represents a patch to a source file, holding a URL, mirror URLs and a checksum to check validity.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Patch {
    pub url: Location,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(serialize_with = "serialize_urls", deserialize_with = "deserialize_urls")]
    pub mirrors: Vec<Url>,
    pub checksum: Checksum,
    pub apply_in: Option<String>,
}

impl Source {
    /// Gets all patches of the source, sorted by id.
    pub fn get_sorted_patches(&self) -> Vec<(u32, &Patch)> {
        let mut vec: Vec<(u32, &Patch)> = self.patches.iter().map(|(key, value)| (*key, value)).collect();
        vec.sort_by_key(|(key, _)| *key);
        vec
    }

    /// Custom deserializer to deserialize integer keys correctly.
    fn deserialize_patches<'de, D>(deserializer: D) -> Result<HashMap<u32, Patch>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let map = HashMap::<String, Patch>::deserialize(deserializer)?;

        map.into_iter()
            .map(|(key, value)| match key.parse() {
                Ok(key) => Ok((key, value)),
                Err(_) => Err(de::Error::invalid_value(de::Unexpected::Str(&key), &"a non-negative integer")),
            })
            .collect()
    }
}

// Custom deserialize implementation of source to differentiate between single and named sources.
impl<'de> Deserialize<'de> for Sources {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value: toml::Value = Deserialize::deserialize(deserializer)?;

        // If the toml contains an url and a checksum, we assume it is a single source
        if value.get("url").is_some() && value.get("checksum").is_some() {
            let single = Source::deserialize(value).map_err(de::Error::custom)?;

            return Ok(Sources::Single(single));
        }

        let named = HashMap::deserialize(value).map_err(de::Error::custom)?;
        Ok(Sources::Named(named))
    }
}

/// This function implements serialization for `Vec<Url>`, because `Url` doesn't implement serialize
/// and we cannot implement it because of the orphan rule.
fn serialize_urls<S>(urls: &[Url], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.collect_seq(urls.iter().map(|u| u.as_str()))
}

/// This function implements deserialization for `Vec<Url>`, because `Url` doesn't implement deserialize
/// and we cannot implement it because of the orphan rule.
fn deserialize_urls<'de, D>(deserializer: D) -> Result<Vec<Url>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let strings = Vec::<String>::deserialize(deserializer)?;
    strings.into_iter().map(|s| Url::parse(&s).map_err(serde::de::Error::custom)).collect()
}
