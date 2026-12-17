// SPDX-License-Identifier: GPL-3.0-only
use thiserror::Error;

use crate::{
    cli::display::{standard_print, styled::Styled},
    installer::types::{PackageIdError, PackageName, Version},
    utils::ioerror,
};

/// The errors that occur when reading or saving the register file.
#[derive(Error, Debug)]
pub enum RegisterError {
    #[error("Package {} could not be found{}", name.style(), match alternative {
        Some(package) => format!("\nDid you mean: {}?", package.style()),
        None => String::new(),
    })]
    PackageNotFound {
        name: PackageName,
        alternative: Option<PackageName>,
    },

    #[error("Version {} could not be found for package {}\nDid you mean:{}", version.style(), name.style(), standard_print::create_list(alternatives.iter().map(|a| a.style())))]
    VersionNotFound {
        name: PackageName,
        version: Version,
        alternatives: Vec<Version>,
    },

    #[error("The register file does not exist or is empty")]
    RegisterDoesNotExist,

    #[error("Cannot add package with invalid package id")]
    PackageIdError(#[from] PackageIdError),

    #[error("Cannot read or write register file")]
    IOError(#[from] ioerror::IOError),

    #[error("Cannot parse register file")]
    ParseError(#[from] toml::de::Error),

    #[error("Cannot serialize register")]
    SerializeError(#[from] toml::ser::Error),
}

pub(super) type Result<T> = std::result::Result<T, RegisterError>;
