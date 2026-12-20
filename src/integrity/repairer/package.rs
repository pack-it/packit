// SPDX-License-Identifier: GPL-3.0-only
use std::{collections::HashSet, fs, path::Path, str::FromStr};

use crate::{
    cli::display::{logging::warning, styled::Styled},
    config::{Config, Repository},
    installer::{
        Installer, InstallerOptions, Symlinker,
        types::{Dependency, PackageId, PackageName, Version},
    },
    integrity::{
        error::{Result, VerifierError},
        utils,
    },
    packager,
    platforms::{
        Target,
        symlink::{self, SymlinkError},
    },
    register::{
        metadata::{LocalMetaHandler, error::LocalMetadataError},
        package_register::PackageRegister,
    },
    repositories::{
        error::RepositoryError,
        manager::RepositoryManager,
        metadata::MetadataProvider,
        types::{Checksum, PackageVersionMeta},
    },
    utils::ioerror::IOResultExt,
};

/// Fixes broken dependency trees by installing the missing packages.
pub fn fix_broken_tree(
    missing: Vec<(PackageId, PackageId)>,
    register: &mut PackageRegister,
    config: &Config,
    manager: &RepositoryManager,
) -> Result<()> {
    for (package, missing_package) in missing {
        let package_version = match register.get_package_version_mut(&missing_package) {
            Some(package_version) => package_version,
            None => {
                // Install the package
                let installer_options = InstallerOptions::default().skip_symlinking(true);
                let mut installer = Installer::new(config, register, manager, installer_options);
                installer.install(&missing_package.clone().into())?;

                // Assume installation worked
                let Some(package_version) = register.get_package_version_mut(&missing_package) else {
                    continue;
                };

                package_version
            },
        };

        // Fix the dependencies directory
        let dependencies_dir = config.prefix_directory.join("dependencies").join(package.to_string()).join(missing_package.name);
        match symlink::remove_symlink(&dependencies_dir) {
            Ok(_) => {},
            Err(SymlinkError::NonSymlink) => {},
            Err(e) => Err(e)?,
        }

        // Insert the package which misses the dependency as dependent
        package_version.dependents.insert(package);

        symlink::create_symlink(&package_version.install_path, &dependencies_dir)?;
    }

    Ok(())
}

/// Fixes inconsistent storage by temporarily removing the missing package from the register and then re-installing the packages.
pub fn fix_inconsistent_storage(
    missing: Vec<PackageId>,
    register: &mut PackageRegister,
    config: &Config,
    manager: &RepositoryManager,
) -> Result<()> {
    for missing_package in missing {
        // Gather the package settings before removing the package from the register
        let (symlinked, active) = match register.get_package(&missing_package.name) {
            Some(package) => (package.symlinked, package.active_version == missing_package.version),
            None => {
                warning!("Inconsistent package cannot be found in Register.toml anymore, even though it was found before");
                (false, false)
            },
        };

        // Temporarily remove the package from the register
        register.remove_package_version(&missing_package);

        let installer_options = InstallerOptions::default().skip_symlinking(!symlinked).skip_active(!active);
        let mut installer = Installer::new(config, register, manager, installer_options);

        installer.install(&missing_package.into())?;
    }

    Ok(())
}

/// Fixes an inconsistent register by gathering still existing data from the Packit directories.
/// Note that this fix depends on working symlinks, which is still yet to be checked at this point.
/// Therefore we can only use them if they exist, otherwise a sensible default has to be used instead.
pub fn fix_inconsistent_register(
    missing: HashSet<PackageId>,
    register: &mut PackageRegister,
    config: &Config,
    manager: &RepositoryManager,
) -> Result<()> {
    let storage_packages = utils::get_storage_packages(config)?;
    let package_directory = config.prefix_directory.join("packages");

    // Sort the missing packages by version descending, because the latest version needs to be the active version
    let mut sorted_missing: Vec<PackageId> = missing.into_iter().collect();
    sorted_missing.sort_by(|x, y| x.version.cmp(&y.version).reverse());

    for package_id in &sorted_missing {
        // Skip if the package already exists in the register (from recursive step)
        if register.get_package_version(package_id).is_some() {
            continue;
        }

        // Use checksum to check if a prebuild was used (use checksum to make sure it's the same prebuild)
        let install_path = &package_directory.join(&package_id.name).join(package_id.version.to_string());
        let (repository_id, _, package_version_meta) = manager.read_package_and_version(&package_id.clone().into(), &Target::current())?;
        let used_prebuild = used_prebuild(manager, &repository_id, package_id, &package_version_meta, install_path)?;

        // First check if the register already lists another version of the package as the active version.
        // If this is the case the state has to be (false, false).
        // Note that if the register lists one version and the active directory lists another the `InvalidActive` check will catch this.
        // Otherwise we can check the active and symlink directories for clues.
        // Also note that it could be possible for two package versions to be present but both not in the register.
        // This will result in the first processed/fixed package to be active, which will be the latest version,
        // because the missing packages are sorted.
        let (active, symlinked) = match register.get_package(&package_id.name) {
            Some(package) if package.active_version != package_id.version => (false, false),
            Some(package) => (true, package.symlinked),

            // If any of the operation fails the default is used (true, true)
            _ => determine_package_state(config, package_id).unwrap_or((true, true)),
        };

        // Get information with the manager
        // Note that this information is valid, but not necessarily the same as before the issue arose
        let package_meta = manager.read_repo_package(&repository_id, &package_id.name)?;
        let dependencies = get_latest_satisfying_packages(&package_version_meta, &storage_packages);
        let source_repository = config.repositories.get(&repository_id).expect("Expected repository in config");

        // Make sure that all dependencies are registered as well
        let missing_dependencies = dependencies.iter().filter(|d| register.get_package_version(d).is_none()).cloned().collect();
        fix_inconsistent_register(missing_dependencies, register, config, manager)?;

        let Some(repository_name) = manager.get_repository_name(&repository_id)? else {
            return Err(VerifierError::UnreachableError {
                msg: "Repository manager cannot find repository id, even though it was given".to_string(),
            });
        };

        register.add_package(
            &package_meta,
            &package_version_meta,
            dependencies,
            source_repository,
            repository_name,
            install_path,
            symlinked,
            active,
            used_prebuild,
        );
    }

    Ok(())
}

/// Tries to determine the active and symlinked state of the package.
/// We try to read the active directory symlinks to determine if the package was active.
/// We try to use the symlinks in the symlink directories to determine if the package was symlinked.
/// Returns `None` if errors occur.
fn determine_package_state(config: &Config, package_id: &PackageId) -> Option<(bool, bool)> {
    let active_directory = config.prefix_directory.join("active");

    // Figure out the active version
    let active_link_path = active_directory.join(&package_id.name);
    let active_target = fs::read_link(&active_link_path).ok()?;
    let target_name = active_target.file_name()?;
    let version = Version::from_str(target_name.to_str()?).ok()?;

    // Check if the package is the active package version
    let active = package_id.version == version;

    // Only symlink the package if it's the active
    let symlinked = match active {
        true => false,
        false => utils::is_package_symlinked(package_id, config).unwrap_or(false),
    };

    Some((active, symlinked))
}

/// Helper function to check if a prebuild was used to install the given package.
/// Checks if the checksum of the package matches the checksum of the corresponding prebuild.
fn used_prebuild(
    manager: &RepositoryManager,
    repository_id: &str,
    package_id: &PackageId,
    package_version_meta: &PackageVersionMeta,
    install_path: &Path,
) -> Result<bool> {
    let prebuilds_list = manager.read_prebuilds_list(repository_id, package_id)?;

    let Some((prebuild_id, prebuild_meta)) = prebuilds_list.get_best_prebuild(&Target::current()) else {
        return Ok(false);
    };

    let revisions = package_version_meta.get_revision_count();
    match manager.get_prebuild_meta(repository_id, package_id, revisions, prebuild_id) {
        Ok(prebuild_file_meta) => {
            let compressed = packager::compress(install_path, prebuild_meta)?;
            let checksum = Checksum::from_bytes(&compressed);
            Ok(prebuild_file_meta.checksum == checksum)
        },
        Err(RepositoryError::PrebuildNotFound { .. }) | Err(RepositoryError::RepositoryNotFoundError { .. }) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Gets the latest satisfying dependencies for a given package from the given storage packages.
/// Assumes that all dependencies are present in the given storage packages.
/// Returns a `HashSet` with all the latest packages which satisfy the dependencies of the given package id.
fn get_latest_satisfying_packages(package_version_meta: &PackageVersionMeta, storage_packages: &HashSet<PackageId>) -> HashSet<PackageId> {
    // Find the latest satisfying dependency
    let mut dependencies = HashSet::new();
    for dependency in &package_version_meta.dependencies {
        let mut latest: Option<&PackageId> = None;
        for package in storage_packages {
            if !dependency.satisfied(&package.name, &package.version) {
                continue;
            }

            match latest {
                Some(id) if id.version < package.version => latest = Some(package),
                Some(_) => {},
                None => latest = Some(package),
            }
        }

        // This assumes that all dependencies can be satisfied with packages in the given storage packages
        if let Some(latest) = latest {
            dependencies.insert(latest.clone());
        }
    }

    dependencies
}

/// Fixes missing local metadata of a package by trying to download it again.
/// If downloading is not possible, tries to re-install the package.
pub fn fix_missing_local_metadata(
    missing: HashSet<PackageId>,
    register: &mut PackageRegister,
    config: &Config,
    manager: &RepositoryManager,
) -> Result<()> {
    let local_meta_handler = LocalMetaHandler::new(&config.prefix_directory);
    for package_id in missing {
        let Some(installed_package_version) = register.get_package_version_mut(&package_id) else {
            warning!("Could not fix missing metadata {}", package_id.style());
            continue;
        };

        // Create repository provider for package
        let repository = Repository::new(
            &installed_package_version.metadata_repository_url,
            &installed_package_version.metadata_repository_provider,
        );
        let Some(provider) = MetadataProvider::create_from_repository(&repository) else {
            warning!("Could not fix missing metadata {}, unable to create provider", package_id.style());
            continue;
        };

        let package_handler = local_meta_handler.get_package(&package_id);
        match package_handler.refresh(&provider, installed_package_version.revision) {
            Ok(updated_metadata) => {
                installed_package_version.update_metadata_refresh(updated_metadata);
                continue;
            },
            Err(LocalMetadataError::RepositoryError(_)) => {
                println!("Trying to re-install {}", package_id.style());
                reinstall_package(&package_id, register, manager, config)?;
            },
            Err(e) => return Err(e.into()),
        };
    }

    Ok(())
}

/// Fixes missing dependencies by adding them to the register.
/// If an installed satisfying package can be found it's used, otherwise the latest version is used instead.
pub fn fix_missing_dependencies(
    missing: Vec<(PackageId, Dependency)>,
    register: &mut PackageRegister,
    manager: &RepositoryManager,
) -> Result<()> {
    for (package_id, missing_dependency) in missing {
        // Try to find an installed satisfying package, if not found use latest version
        let package = match register.get_latest_satisfying_package(&missing_dependency) {
            Some(package) => package.package_id.clone(),
            None => {
                let (repository_id, package_metadata) = manager.read_package(missing_dependency.get_name())?;
                let version_metadata = manager.read_latest_supported_version(&repository_id, &package_metadata, &Target::current())?;
                PackageId::new(missing_dependency.get_name().clone(), version_metadata.version)
            },
        };

        // Set the dependency in the register
        let Some(package_version) = register.get_package_version_mut(&package_id) else {
            continue;
        };

        package_version.dependencies.insert(package);
    }

    Ok(())
}

/// Fixes the invalid dependencies issue.
pub fn fix_invalid_dependencies(invalid: Vec<(PackageId, PackageId)>, register: &mut PackageRegister) -> Result<()> {
    for (package, invalid_dependency) in invalid {
        // Assume the given package exists (continue otherwise)
        let Some(package_version) = register.get_package_version_mut(&package) else {
            continue;
        };

        package_version.dependencies.remove(&invalid_dependency);
    }

    Ok(())
}

/// Fixes the missing dependents issue.
pub fn fix_missing_dependents(missing: Vec<(PackageId, PackageId)>, register: &mut PackageRegister) {
    for (child, parent) in missing {
        let Some(package_version) = register.get_package_version_mut(&child) else {
            warning!("Could not fix missing dependents for {}", child.style());
            continue;
        };

        package_version.dependents.insert(parent);
    }
}

/// Fixes the invalid dependents issue.
pub fn fix_invalid_dependents(invalid: Vec<(PackageId, PackageId)>, register: &mut PackageRegister) {
    for (child, parent) in invalid {
        let Some(package_version) = register.get_package_version_mut(&child) else {
            warning!("Could not fix invalid dependents for {}", child.style());
            continue;
        };

        package_version.dependents.remove(&parent);
    }
}

/// Fixes the missing or incorrect dependency symlinks (incorrect meaning they point to the wrong file).
pub fn fix_missing_dir_dependencies(missing: Vec<(PackageId, PackageId)>, config: &Config) -> Result<()> {
    for (package, dependency) in missing {
        let dependencies_dir = config.prefix_directory.join("dependencies").join(package.to_string());
        let symlink_destination = config.prefix_directory.join("packages").join(&dependency.name).join(dependency.version.to_string());
        let dependency_symlink = dependencies_dir.join(&dependency.name);

        // Remove any existing symlink
        _ = symlink::remove_symlink(&dependency_symlink);

        // Make sure that the dependencies directory exists
        if !fs::exists(&dependencies_dir).err_with_path("check existence of", &dependencies_dir)? {
            fs::create_dir_all(&dependencies_dir).err_with_path("create dirs", &dependencies_dir)?;
        }

        // Create the correct symlink
        symlink::create_symlink(&symlink_destination, &dependency_symlink)?;
    }

    Ok(())
}

/// Fixes the invalid active issue.
pub fn fix_invalid_active(invalid: Vec<PackageName>, register: &mut PackageRegister, config: &Config) -> Result<()> {
    let symlinker = Symlinker::new(config);
    for package_name in invalid {
        let Some(package) = register.get_package_mut(&package_name) else {
            warning!("Could not fix invalid active for {}", package_name.style());
            continue;
        };

        // Set the active to the latest installed version of the package
        if let Some(version) = package.versions.keys().max() {
            package.active_version = version.clone();
        }

        let package_id = PackageId::new(package_name.clone(), package.active_version.clone());
        let symlinked = package.symlinked;
        symlinker.set_active(register, &package_id, symlinked)?;
    }

    Ok(())
}

/// Fixes the forbidden link issue.
pub fn fix_forbidden_link(forbidden: Vec<PackageName>, register: &mut PackageRegister, config: &Config) -> Result<()> {
    let symlinker = Symlinker::new(config);

    // Unlink all packages which shouldn't be symlinked
    for package_name in forbidden {
        symlinker.unlink_package(register, &package_name)?;
    }

    Ok(())
}

/// Fixes the missing links issue.
pub fn fix_missing_links(missing: Vec<PackageName>, register: &mut PackageRegister, config: &Config) -> Result<()> {
    let symlinker = Symlinker::new(config);

    // Re-link all packages which have missing symlinks
    for package_name in &missing {
        let Some(package) = register.get_package(package_name) else {
            warning!("Could not find package {} for fix, skipping", package_name.style());
            continue;
        };

        let package_id = PackageId::new(package_name.clone(), package.active_version.clone());
        let Some(package_version) = register.get_package_version(&package_id) else {
            warning!("Could not find package {} for fix, skipping", package_id.style());
            continue;
        };

        let install_path = package_version.install_path.clone();
        symlinker.unlink_package(register, package_name)?;
        symlinker.create_symlinks(&install_path, false)?;

        if let Some(package) = register.get_package_mut(package_name) {
            package.symlinked = true;
        };
    }

    Ok(())
}

/// Tries to fix packages by re-installing those packages.
pub fn try_reinstall(packages: Vec<PackageId>, register: &mut PackageRegister, manager: &RepositoryManager, config: &Config) -> Result<()> {
    for package in packages {
        reinstall_package(&package, register, manager, config)?;
    }

    Ok(())
}

/// Uninstalls a package and then reinstalls it.
fn reinstall_package(package_id: &PackageId, register: &mut PackageRegister, manager: &RepositoryManager, config: &Config) -> Result<()> {
    // Figure out the active version
    let Some(package) = register.get_package(&package_id.name) else {
        return Ok(());
    };

    // Check if the package should be the active and symlinked package when installed
    let active = package_id.version == package.active_version;
    let symlinked = package.symlinked;

    // Gather dependents
    let Some(package_version) = register.get_package_version(package_id) else {
        return Ok(());
    };
    let dependents = package_version.dependents.clone();

    // Check if the package is available in any repository
    let optional_id = package_id.clone().into();
    if let Err(e) = manager.read_package_and_version(&optional_id, &Target::current()) {
        warning!("Skipping re-install of {}", package_id.style());
        return Err(e.into());
    }

    // Temporarily remove the package
    let installer_options = InstallerOptions::default().skip_symlinking(!package.symlinked).skip_active(true);
    let mut installer = Installer::new(config, register, manager, installer_options);
    installer.uninstall(&optional_id)?;

    // Re-install the package
    installer.install(&optional_id)?;

    // Re-add package as dependent
    for dependent in &dependents {
        let Some(package_version) = register.get_package_version_mut(dependent) else {
            return Ok(());
        };

        package_version.dependencies.insert(package_id.clone());
    }

    // Add the dependents to the package
    if let Some(package_version) = register.get_package_version_mut(package_id) {
        package_version.dependents = dependents;
    }

    // Set the package as the active package if active before
    if active {
        Symlinker::new(config).set_active(register, package_id, symlinked)?;
    }

    Ok(())
}
