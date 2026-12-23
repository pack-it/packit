// SPDX-License-Identifier: GPL-3.0-only
use std::{io::Read, str::FromStr};

use reqwest::{StatusCode, blocking::Response};
use url::Url;

use crate::{
    installer::{types::PackageId, unpack::ArchiveExtension},
    repositories::{
        error::{RepositoryError, Result},
        prebuilds::provider::PrebuildProviderImpl,
        types::{PrebuildFileId, PrebuildFileMeta},
    },
    utils::requests,
};

pub const WEB_PREBUILD_PROVIDER_ID: &str = "web";

/// The web prebuild provider, reading prebuild packages from a web repository.
pub struct WebPrebuildProvider {
    url: Url,
}

impl PrebuildProviderImpl for WebPrebuildProvider {
    fn get_prebuild_meta(&self, package_id: &PackageId, revision: u64, prebuild_id: &str) -> Result<PrebuildFileMeta> {
        let (_, response) = self.read_file_path(package_id, revision, prebuild_id, "toml")?;
        let metadata_string = response.text()?;

        Ok(toml::de::from_str(&metadata_string)?)
    }

    fn read_prebuild(&self, prebuild_file_id: &PrebuildFileId) -> Result<(ArchiveExtension, Box<dyn Read>)> {
        let (url, response) = self.read_file_path(
            prebuild_file_id.package_id,
            prebuild_file_id.revision,
            prebuild_file_id.prebuild_id,
            prebuild_file_id.extension,
        )?;

        Ok((ArchiveExtension::from_path(url.as_ref()), Box::new(response)))
    }
}

impl WebPrebuildProvider {
    /// Creates a new web prebuild provider for the given url.
    /// Returns `None` if the url is invalid.
    pub fn from_url(url: &str) -> Option<Self> {
        // Ensure the url ends in a '/', so the join function adds the path on top of the existing path
        let url = Url::from_str(&format!("{url}/")).ok()?;

        Some(Self { url })
    }

    /// Reads a file from the repository and return the url and response.
    /// Returns `None` if the file cannot be found in the repository.
    /// Returns a `UrlParseError` if the created url cannot be parsed.
    fn read_file_path(&self, package_id: &PackageId, revision: u64, prebuild_id: &str, extension: &str) -> Result<(Url, Response)> {
        let prefix = package_id.name.get_prefix().to_string();
        let package_name = &package_id.name;
        let package_version = &package_id.version.to_string();
        let file_name = format!("{package_id}-{revision}-{prebuild_id}.{extension}");

        let path = format!("packages/{prefix}/{package_name}/{package_version}/{file_name}");
        let url = self.url.join(&path)?;

        let response = requests::get(url.clone())?;

        // Check if the url exists
        if response.status() == StatusCode::NOT_FOUND {
            return Err(RepositoryError::PrebuildNotFound {
                prebuild_id: prebuild_id.into(),
                package_id: package_id.clone(),
                revision,
            });
        }

        // Return an error if something went wrong with the request (apart from not found error)
        if !response.status().is_success() {
            return Err(RepositoryError::UnsuccessfulRequest(response.status()));
        }

        Ok((url, response))
    }
}
