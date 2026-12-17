// SPDX-License-Identifier: GPL-3.0-only
use std::{fs, iter, path::Path};

use crate::{
    config::Config,
    installer::{
        error::{InstallerError, Result},
        types::{PackageId, PackageName, Version},
    },
    platforms::symlink,
    register::package_register::PackageRegister,
    utils::{io, ioerror::IOResultExt},
};

/// All directories of a package that should be symlinked.
pub const SYMLINK_DIRECTORIES: &[&str] = &["bin", "include", "lib", "share", "gnubin"];

/// Manages symlink operations for installing, uninstalling and changing active and symlink states of packages.
pub struct Symlinker<'a> {
    config: &'a Config,
}

impl<'a> Symlinker<'a> {
    /// Creates a new `Symlinker`.
    pub fn new(config: &'a Config) -> Self {
        Self { config }
    }

    /// Creates symlinks from Packit's "bin", "include", "lib", "share", etc. directories to
    /// the "bin", "include", "lib", "share", etc. directories in a given package directory.
    /// Could return an IO error.
    pub fn create_symlinks(&self, package_directory: &Path, overwrite: bool) -> Result<()> {
        let prefix_dir = Path::new(&self.config.prefix_directory);

        // Symlink package directories bin, include, lib, share, etc.
        for dir_name in SYMLINK_DIRECTORIES {
            let package_dir_path = package_directory.join(dir_name);
            let prefix_dir_path = prefix_dir.join(dir_name);

            io::create_folder_symlinks(&package_dir_path, &prefix_dir_path, overwrite)?;
        }

        Ok(())
    }

    /// Sets a package to active and creates the appropriate symlinks for it, based on the `should_symlink` parameter.
    /// Could return an `InstallerError::PackageNotFound`, a `RegisterError` or an IO error.
    pub fn set_active(&self, register: &mut PackageRegister, package_id: &PackageId, should_symlink: bool) -> Result<()> {
        // Get package to set to active
        // TODO: This would be an unexpected error (Also all the places that previously had unreachable error)
        let package_version = register.get_package_version(package_id)?;

        let global_active_path = Path::new(&self.config.prefix_directory).join("active");
        let active_path = global_active_path.join(&package_version.package_id.name);

        let package_directory = self.config.prefix_directory.join("packages").join(&package_id.name);

        // Remove symlinks for all package symlinked directories
        for dir_name in SYMLINK_DIRECTORIES.iter().chain(iter::once(&"active")) {
            let prefix_dir_path = self.config.prefix_directory.join(dir_name);

            io::remove_symlinks(&prefix_dir_path, &package_directory)?;
        }

        // Create active symlink
        fs::create_dir_all(&global_active_path).err_with_path("create dirs", &global_active_path)?;
        symlink::create_symlink(&package_version.install_path, &active_path)?;

        // Only create new symlinks if we should symlink
        if should_symlink {
            self.create_symlinks(Path::new(&package_version.install_path), false)?;
        }

        // Updates the active version and sets its symlinked state
        let package = register.get_package_mut(&package_id.name)?;
        package.active_version = package_id.version.clone();
        package.symlinked = should_symlink;

        // Save package storage
        register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        Ok(())
    }

    /// Unlinks a package based on a given package name.
    /// Could return an `InstallerError::PackageNotFound`, a `RegisterError` or an IO error.
    pub fn unlink_package(&self, register: &mut PackageRegister, package_name: &PackageName) -> Result<()> {
        let package = register.get_package(package_name)?;

        // Check if the package is already symlinked
        if !package.symlinked {
            return Ok(());
        }

        // Get active package version
        let package_version = package.get_package_version(&package.active_version)?;
        self.remove_package_symlinks(&package_version.install_path)?;

        // Update symlinked state in package register
        register.get_package_mut(package_name)?.symlinked = false;

        // Save package register
        register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        Ok(())
    }

    /// Remove all symlinks that are in any of the `SYMLINK_DIRECTORIES`.
    /// This is an internal function and should normally not be called from outside.
    /// It is mainly public to remove symlinks for broken package installations.
    pub fn remove_package_symlinks(&self, install_path: &Path) -> Result<()> {
        for entry in fs::read_dir(&self.config.prefix_directory).err_with_path("read", &self.config.prefix_directory)? {
            let entry = entry.err_with_path("iterate", &self.config.prefix_directory)?;

            let file_type = entry.file_type().err_with_path("get filetype of", entry.path())?;
            if file_type.is_dir() && SYMLINK_DIRECTORIES.iter().any(|x| *x == entry.file_name()) {
                io::remove_symlinks(&entry.path(), install_path)?;
            }
        }

        Ok(())
    }

    /// Switches a dependency of a package to another version.
    /// Updates the register with the changed dependencies.
    pub fn switch_dependency(
        &self,
        register: &mut PackageRegister,
        package_id: &PackageId,
        dependency: &PackageId,
        new_version: Version,
    ) -> Result<()> {
        // Add dependent to new dependency
        let new_dependency = PackageId::new(dependency.name.clone(), new_version);
        let new_dependency_package = register.get_package_version_mut(&new_dependency)?;
        new_dependency_package.dependents.insert(package_id.clone());
        let new_dependency_install_path = new_dependency_package.install_path.clone();

        // Remove dependent from old dependency
        let old_dependency = register.get_package_version_mut(dependency)?;
        old_dependency.dependents.remove(package_id);

        // Change dependency in register
        let package = register.get_package_version_mut(package_id)?;
        // Check if the package was a dependency
        if !package.dependencies.remove(dependency) {
            return Err(InstallerError::NotADependency {
                package_id: package_id.clone(),
                dependency: dependency.clone(),
            });
        }

        package.dependencies.insert(new_dependency);

        // Switch symlink to link to new version
        let link_path = self.config.prefix_directory.join("dependencies").join(package_id.to_string()).join(&dependency.name);
        symlink::remove_symlink(&link_path)?;
        symlink::create_symlink(&new_dependency_install_path, &link_path)?;

        // Save package register
        register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        Ok(())
    }
}
