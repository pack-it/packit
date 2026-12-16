// SPDX-License-Identifier: GPL-3.0-only
use std::{collections::HashSet, fs, path::Path, str::FromStr};

use crate::{
    config::Config,
    installer::{
        self,
        types::{PackageId, PackageName, Version},
    },
    integrity::error::{Result, VerifierError},
    utils::ioerror::IOResultExt,
};

/// Gets all the packages stored in the prefix/packages directory.
pub fn get_storage_packages(config: &Config) -> Result<HashSet<PackageId>> {
    let package_directory = config.prefix_directory.join("packages");
    let mut packages = Vec::new();
    for file_package in fs::read_dir(&package_directory).err_with_path("read", &package_directory)? {
        let file_package = file_package.err_with_path("iterate", &package_directory)?;
        if !file_package.path().is_dir() {
            continue;
        }

        // Get the package name
        let package_name = file_package.file_name();
        let package_name = package_name.to_str().ok_or(VerifierError::InvalidUnicodeError)?;
        let package_name = PackageName::from_str(package_name)?;

        for file_version in fs::read_dir(file_package.path()).err_with_path("read", file_package.path())? {
            let file_version = file_version.err_with_path("iterate", file_package.path())?;
            if !file_version.path().is_dir() {
                continue;
            }

            // Get the version, and create the package id
            let version = Version::from_str(file_version.file_name().to_str().ok_or(VerifierError::InvalidUnicodeError)?)?;
            let package_id = PackageId::new(package_name.clone(), version);

            packages.push(package_id);
        }
    }

    Ok(packages.into_iter().collect())
}

/// Checks if a package is symlinked in the symlink directories.
/// Returns true if the package is symlinked, false otherwise.
pub fn is_package_symlinked(package_id: &PackageId, config: &Config) -> Result<bool> {
    let package_path = config.prefix_directory.join("packages").join(&package_id.name).join(package_id.version.to_string());
    for directory_name in installer::SYMLINK_DIRECTORIES {
        let symlink_directory = config.prefix_directory.join(directory_name);
        let directory = package_path.join(directory_name);

        // Continue if the directory doesn't exist in the package
        if !fs::exists(&directory).err_with_path("check existence of", &directory)? {
            continue;
        }

        if check_symlinks(&directory, &symlink_directory)? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Checks if a symlink can be found for the given directory.
/// Returns true if a symlink cannot be found, false otherwise.
/// TODO: Write unit tests for this
pub fn check_symlinks(directory: &Path, symlink_directory: &Path) -> Result<bool> {
    for file in fs::read_dir(directory).err_with_path("read", directory)? {
        let file = file.err_with_path("iterate", directory)?;
        let file_path = file.path();

        // Recurse for directories
        if file_path.is_dir() {
            if check_symlinks(&file_path, &symlink_directory.join(file.file_name()))? {
                return Ok(true);
            }

            continue;
        }

        // Read the symlink metadata to check if the symlink exists
        if fs::symlink_metadata(symlink_directory.join(file.file_name())).is_err() {
            return Ok(true);
        }
    }

    Ok(false)
}
