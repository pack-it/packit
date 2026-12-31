// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

use crate::{
    builder::Builder,
    cli::display::{
        ProgressBar, QuestionResponse, Spinner, ask_user,
        logging::{debug, error, warning},
        standard_print,
        styled::{MapStyled, Styled},
    },
    config::Config,
    installer::{
        InstallLabel, ScriptEnv, ScriptEnvError,
        error::{InstallerError, Result},
        install_tree::{InstallMeta, InstallTree, InstallTreeBuilder, InstallType},
        options::InstallerOptions,
        scripts::{self, ScriptData, ScriptError},
        symlinker::Symlinker,
        types::{OptionalPackageId, PackageId, PackageName, Version},
        unpack::unpack,
    },
    platforms::{DEFAULT_PREFIX, Target, permissions, symlink},
    register::{
        installed_package_version::InstalledPackageVersion,
        metadata::{LocalMetaHandler, error::LocalMetadataError},
        package_register::PackageRegister,
    },
    repositories::{
        manager::RepositoryManager,
        types::{Checksum, PackageTarget, PrebuildFileId},
    },
    utils::{io, ioerror::IOResultExt, reading::ReadExt},
};

/// The installer of Packit, managing the installation of packages on the system.
pub struct Installer<'a> {
    config: &'a Config,
    register: &'a mut PackageRegister,
    repository_manager: &'a RepositoryManager<'a>,
    options: InstallerOptions,
}

impl<'a> Installer<'a> {
    /// Creates a new installer.
    pub fn new(
        config: &'a Config,
        register: &'a mut PackageRegister,
        repository_manager: &'a RepositoryManager,
        options: InstallerOptions,
    ) -> Self {
        Self {
            config,
            register,
            repository_manager,
            options,
        }
    }

    /// Installs the given package and its dependencies.
    /// Returns a `PackageId` from the installed package if successful.
    /// Returns an `InstallerError::PermissionsError` if the current user doesn't have the correct permissions.
    /// Returns an `InstallerError::AlreadyInstalledError` if the package already exists.
    /// Returns an `InstallerError::InstallationCanceled` if the installation is canceled.
    pub fn install(&mut self, optional_id: &OptionalPackageId) -> Result<PackageId> {
        // Check if we can write to the prefix directory
        if !self.can_write_prefix_dir()? {
            return Err(InstallerError::PermissionsError);
        }

        // Make sure that repositories already used for installed packages which are not in the `Config.toml` anymore
        // don't conflict with the current repository
        let conflicts = self.repository_manager.repository_conflicts_with(self.config, self.register.get_repository_names())?;
        if !conflicts.is_empty() {
            return Err(InstallerError::IncompatibleRepositories { conflicts });
        }

        // Read package and version metadata
        let (repository_id, package_metadata, version_metadata) =
            self.repository_manager.read_package_and_version(optional_id, &Target::current())?;

        // Create a package id of the current package
        let version = &version_metadata.version;
        let package_id = optional_id.versioned_or_cloned(version);

        // Check if this package version is already installed
        if self.register.get_package_version(&package_id).is_some() {
            return Err(InstallerError::AlreadyInstalledError { package_id });
        }

        // If the version isn't specified check if a package with this package name is already installed (otherwise a user can get two different version installed without knowing)
        if optional_id.version.is_none() && self.register.get_package(&optional_id.name).is_some() {
            let question = format!(
                "The package {} is already installed, but a newer version {} is available. Do you wish to install the latest version as well?",
                optional_id.style(),
                version.style()
            );
            if ask_user(&question, QuestionResponse::No)?.is_no_or_invalid() {
                return Err(InstallerError::InstallationCanceled {
                    reason: "A version of this package was already installed".to_string(),
                });
            }
        }

        // Ask user to build all packages if the prefix directory is not the default prefix
        if self.config.prefix_directory != Path::new(DEFAULT_PREFIX) {
            let question = "You're not using the default prefix, would you like to build all packages from source instead?";
            if ask_user(question, QuestionResponse::Yes)?.is_no_or_invalid() {
                return Err(InstallerError::InstallationCanceled {
                    reason: "packages cannot be installed without building from source".into(),
                });
            }

            self.options.install_type = InstallType::BuildAll;
        }

        // Get the metadata of the package for the current target
        let Some(repository_name) = self.repository_manager.get_repository_name(&repository_id)? else {
            return Err(InstallerError::UnreachableError {
                msg: "Repository manager cannot find repository id, even though it was given".to_string(),
            });
        };
        let target_bounds = version_metadata.get_best_target(&Target::current())?;
        let root_meta = InstallMeta {
            package_metadata,
            version_metadata,
            repository_id,
            repository_name,
            target_bounds,
        };

        let install_label = InstallLabel::new(self.options.install_type.clone(), false);

        // Create the install tree based on the install type
        println!("Building dependency tree for {}", package_id.style());
        let mut tree_builder = InstallTreeBuilder::new(self.register, self.repository_manager);
        let dependency_tree = tree_builder.create_tree(package_id.clone(), root_meta, install_label)?;
        println!();

        self.install_nodes(&dependency_tree)?;

        if !self.options.keep_build {
            let removed = self.remove_build_dependencies(0, &dependency_tree)?;
            if !removed.is_empty() {
                print!("Removed build dependencies: ");
                standard_print::print_list_or_none(removed.iter().map_styled());
            }
        }

        Ok(package_id)
    }

    // TODO: Implement parallelization
    /// Installs all packages based on the given install tree. For each package the install type is considered.
    /// Returns an `InstallerError::InstallationCanceled` if the installation has been canceled (by the user).
    fn install_nodes(&mut self, tree: &InstallTree) -> Result<()> {
        // Note that by way of construction of the tree iterating in reverse will always install bottom up
        for node in tree.get_nodes().iter().rev() {
            // Continue if the package has already been installed (maybe by another earlier node from another branch)
            if self.register.get_package_version(node.get_package_id()).is_some() {
                continue;
            }

            // Get the value or continue if there is no value (package is already satisfied)
            let node_value = match node.get_value() {
                Some(value) => value,
                None if *node.get_label().get_type() == InstallType::Installed => continue,
                None => {
                    return Err(InstallerError::UnreachableError {
                        msg: "Node value is None without InstallType::Installed".to_string(),
                    });
                },
            };

            // Save the packages current state. When the state is `None` it means no other version of this package has been installed yet.
            // The state consists of symlink state and active version.
            let state = self.register.get_package(&node.get_package_id().name).map(|p| (p.symlinked, p.active_version.clone()));

            let dependencies = tree.get_children_ids_filtered(node, InstallLabel::is_dependency);
            let result = match node.get_label().get_type() {
                InstallType::Build | InstallType::BuildAll => self.install_package(node_value, dependencies, false),
                _ => self.install_package(node_value, dependencies, true),
            };

            if result.is_ok() {
                continue;
            }

            // Don't execute rollback if the `skip-rollback` flag is specified (return the error early)
            if self.options.skip_rollback {
                return result;
            }

            // Rollback the installation
            if let Err(e) = self.rollback(node.get_package_id(), state) {
                error!(e, "Failed to rollback installation of {}", node.get_package_id().style());
            }

            result?
        }

        Ok(())
    }

    /// Downloads and installs a package. This is done with a build from the source code or with pre-builds.
    fn install_package(&mut self, install_meta: &InstallMeta, dependencies: HashSet<PackageId>, use_prebuild: bool) -> Result<()> {
        // Create the package id and install directory
        let package_id = PackageId::new(
            install_meta.package_metadata.name.clone(),
            install_meta.version_metadata.version.clone(),
        );
        let install_directory = self.config.prefix_directory.join("packages").join(&package_id.name).join(package_id.version.to_string());

        // Return early if the package has been installed by another node in the sequence (duplicates can exist)
        if self.register.get_package_version(&package_id).is_some() {
            return Ok(());
        }

        // Create install directory if it does not exist
        if !fs::exists(&install_directory).err_with_path("check existence of", &install_directory)? {
            fs::create_dir_all(&install_directory).err_with_path("create dirs", &install_directory)?;
        }

        let version_meta = &install_meta.version_metadata;
        let script_args = version_meta.get_script_args(&install_meta.target_bounds)?;
        let target_meta = version_meta.get_target(&install_meta.target_bounds)?;

        if let Some(notice) = &version_meta.preinstall_notice {
            println!("{notice}");
        }
        if let Some(notice) = &target_meta.preinstall_notice {
            println!("{notice}");
        }

        self.execute_preinstall(&package_id, install_meta, &install_directory, &script_args)?;

        // Get source repository for register before actually installing package
        let source_repository = self.config.repositories.get(&install_meta.repository_id).expect("Expected repository in config");

        self.create_dependency_symlinks(&package_id, &dependencies)?;

        // Get build version of package
        match use_prebuild {
            true => {
                let revision = install_meta.version_metadata.get_revision_count();
                self.download_prebuild(&install_meta.repository_id, &package_id, revision, &install_directory)?
            },
            false => Builder::new(
                self.config,
                self.register,
                self.repository_manager,
                self.options.verbose,
                self.options.execute_build_test,
                self.options.pause_build,
            )
            .build(install_meta, &install_directory)?,
        }

        // Set correct permissions for the installed package
        permissions::set_packit_permissions(&install_directory, self.config.multiuser, true)?;

        // Refresh the local metadata for the new package
        let current_revision = install_meta.version_metadata.get_revision_count();
        let provider = self.repository_manager.get_metadata_provider(&install_meta.repository_id)?;
        let local_metadata = LocalMetaHandler::new(&self.config.prefix_directory).get_package(&package_id);
        let updated_metadata = local_metadata.refresh(provider, current_revision)?;

        self.execute_postinstall(&package_id, install_meta, &install_directory, &script_args)?;

        // Only run the test if the skip test option is false
        if !self.options.skip_test {
            let mut installed_dependencies = Vec::new();
            for dependency in &dependencies {
                let Some(installed_package_version) = self.register.get_package_version(dependency) else {
                    return Err(InstallerError::UnreachableError {
                        msg: "Dependency package version cannot be found even though it was checked right before".to_string(),
                    });
                };
                installed_dependencies.push(installed_package_version);
            }

            self.execute_test(
                &package_id,
                install_meta,
                &install_directory,
                &script_args,
                target_meta,
                installed_dependencies,
            )?;
        }

        // Only add to the register when the entire package installation is done
        self.register.add_package(
            &install_meta.package_metadata,
            &install_meta.version_metadata,
            dependencies.clone(),
            source_repository,
            install_meta.repository_name.clone(),
            &install_directory,
            false,
            false,
            use_prebuild,
        );

        let installed_package_version = match self.register.get_package_version_mut(&package_id) {
            Some(installed_package_version) => installed_package_version,
            None => {
                return Err(InstallerError::UnreachableError {
                    msg: "Package version cannot be found even though it was inserted right before".to_string(),
                });
            },
        };
        installed_package_version.update_metadata_refresh(updated_metadata);

        self.register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        // Only do symlinking after the package has successfully been installed, so users cannot use a broken package
        self.determine_active(install_meta, &package_id, target_meta)?;

        if let Some(notice) = &version_meta.postinstall_notice {
            println!("{notice}");
        }
        if let Some(notice) = &target_meta.postinstall_notice {
            println!("{notice}");
        }

        Ok(())
    }

    /// Executes the preinstall script of the given package if it exists.
    fn execute_preinstall(
        &self,
        package_id: &PackageId,
        install_meta: &InstallMeta,
        install_directory: &Path,
        script_args: &HashMap<&str, &str>,
    ) -> Result<()> {
        // Check if preinstall script should be used
        let target_meta = install_meta.version_metadata.get_target(&install_meta.target_bounds)?;
        let use_script = target_meta.use_preinstall.unwrap_or(install_meta.version_metadata.use_preinstall.unwrap_or(false));
        if !use_script {
            debug!("Skipping preinstall script execution since metadata does not define it");
            return Ok(());
        }

        // Download preinstall script if it exists
        let script_path = install_meta.version_metadata.get_preinstall_script_path(&install_meta.target_bounds)?;
        let script_file = scripts::download_script(self.repository_manager, &script_path, &package_id.name, &install_meta.repository_id)?;

        let script_data = ScriptData::new(
            &script_file,
            &install_directory,
            package_id,
            self.config,
            script_args,
            self.options.verbose,
        );

        let message = format!("Executing preinstall of {}", package_id.style());

        // Only show a spinner when not verbose
        if self.options.verbose {
            println!("{message}");
            scripts::run_pre_script(&script_data, install_directory)?;
            return Ok(());
        }

        // Run script with spinner shown
        let spinner = Spinner::new(message);
        spinner.show();
        scripts::run_pre_script(&script_data, install_directory)?;
        spinner.finish();

        Ok(())
    }

    /// Creates the symlinks for all package dependencies in the `dependencies` directory.
    fn create_dependency_symlinks(&self, current_package: &PackageId, dependencies: &HashSet<PackageId>) -> Result<()> {
        // Prevent creating an empty directory
        if dependencies.is_empty() {
            return Ok(());
        }

        // Create package dependencies directory
        let dependency_directory_path = self.config.prefix_directory.join("dependencies").join(current_package.to_string());
        fs::create_dir_all(&dependency_directory_path).err_with_path("create dirs", &dependency_directory_path)?;

        // Create symlinks to all dependencies
        for dependency in dependencies {
            let original = self.config.prefix_directory.join("packages").join(&dependency.name).join(dependency.version.to_string());
            let link = dependency_directory_path.join(&dependency.name);
            symlink::create_symlink(&original, &link)?;
        }

        Ok(())
    }

    /// Downloads a package pre-build and unpacks it into the given destination directory.
    /// Returns an `InstallerError::ChecksumError` if the pre-build checksum doesn't match.
    fn download_prebuild(&self, repository_id: &str, package: &PackageId, revision: u64, destination_dir: impl AsRef<Path>) -> Result<()> {
        // Get the id of the prebuild
        let prebuilds_list = self.repository_manager.read_prebuilds_list(repository_id, package)?;
        let (prebuild_id, _) = prebuilds_list.get_best_prebuild(&Target::current()).ok_or(InstallerError::NoSupportedPrebuild {
            package_id: package.clone(),
        })?;

        let prebuild_meta = self.repository_manager.get_prebuild_meta(repository_id, package, revision, prebuild_id)?;

        // Show download progress bar
        let message = format!("Downloading {} prebuild from '{}'", package.name.style(), repository_id);
        let mut progressbar = ProgressBar::new(prebuild_meta.size.0.into(), message);

        // Download prebuild
        let prebuild_file_id = PrebuildFileId::from(package, revision, prebuild_id, &prebuild_meta);
        let (extension, prebuild_read) = self.repository_manager.read_prebuild(repository_id, &prebuild_file_id)?;
        let size = prebuild_meta.size.0 as usize;
        let bytes = prebuild_read.read_progress(Some(size), |x| progressbar.set_position(x as u64)).err_operation("read prebuild bytes")?;

        // Calculate the checksum
        let calculated_checksum = Checksum::from_bytes(&bytes);

        // Check equality of checksum
        match prebuild_meta.checksum == calculated_checksum {
            true => debug!("{} prebuild checksum matches", package.style()),
            false => return Err(InstallerError::ChecksumError),
        }

        // Unpack the prebuild to the destination
        unpack(&package.name.style().to_string(), extension, bytes, &destination_dir, false)?;

        Ok(())
    }

    /// Executes the postinstall script of the given package if it exists.
    fn execute_postinstall(
        &self,
        package_id: &PackageId,
        install_meta: &InstallMeta,
        install_directory: &Path,
        script_args: &HashMap<&str, &str>,
    ) -> Result<()> {
        // Check if postinstall script should be used
        let target_meta = install_meta.version_metadata.get_target(&install_meta.target_bounds)?;
        let use_script = target_meta.use_postinstall.unwrap_or(install_meta.version_metadata.use_postinstall.unwrap_or(false));
        if !use_script {
            debug!("Skipping postinstall script execution since metadata does not define it");
            return Ok(());
        }

        // Download postinstall script if it exists
        let script_path = install_meta.version_metadata.get_postinstall_script_path(&install_meta.target_bounds)?;
        let script_file = scripts::download_script(self.repository_manager, &script_path, &package_id.name, &install_meta.repository_id)?;

        let script_data = ScriptData::new(
            &script_file,
            &install_directory,
            package_id,
            self.config,
            script_args,
            self.options.verbose,
        );

        let message = format!("Executing postinstall of {}", package_id.style());

        // Only show a spinner when not verbose
        if self.options.verbose {
            println!("{message}");
            scripts::run_post_script(&script_data)?;
            return Ok(());
        }

        // Run script with spinner shown
        let spinner = Spinner::new(message);
        spinner.show();
        scripts::run_post_script(&script_data)?;
        spinner.finish();

        Ok(())
    }

    /// Determines if a package should be active. If it should be, symlinks are created and the appropriate fields in the register are adjusted.
    fn determine_active(&mut self, install_meta: &InstallMeta, package_id: &PackageId, target: &PackageTarget) -> Result<()> {
        // Check if symlinking should be skipped
        let mut should_symlink = !self.options.skip_symlinking
            && !match target.skip_symlinking {
                Some(skip_symlinking) => skip_symlinking,
                None => install_meta.version_metadata.skip_symlinking,
            };

        // Check if the package has conflicting packages
        if should_symlink {
            let package_conflicts = &install_meta.package_metadata.conflicts_with;
            let local_meta_handler = LocalMetaHandler::new(&self.config.prefix_directory);
            let conflicts = local_meta_handler.get_conflicting_packages(self.register, &package_id.name, package_conflicts)?;
            if !conflicts.is_empty() {
                warning!("Skipping symlinking because of conflicting packages:");
                standard_print::print_list(conflicts.iter().map_styled());
                should_symlink = false;
            }
        }

        let mut should_set_active = true;

        // Check if we have a previous active install
        if let Some(installed_package) = self.register.get_package(&package_id.name) {
            if installed_package.versions.len() > 1 {
                // Skip if skip active is specified in the install options
                if self.options.skip_active {
                    should_set_active = false;
                }

                // Prompt user if the installed version is newer than the version currently installing
                if should_set_active && installed_package.active_version > install_meta.version_metadata.version {
                    let question = format!(
                        "A newer version ({}) of this package is currently active, do you want to change the active version to the older version ({})?",
                        installed_package.active_version.style(),
                        install_meta.version_metadata.version.style()
                    );
                    should_set_active = ask_user(&question, QuestionResponse::No)?.is_yes();
                }

                // Prompt user if the installed version is not symlinked and we're not skipping symlinking
                if should_set_active && !installed_package.symlinked && should_symlink {
                    let question = format!(
                        "The current active version of {} ({}) is not symlinked, do you want to proceed with symlinking the newly installed version",
                        package_id.name.style(),
                        installed_package.active_version.style()
                    );
                    should_symlink = ask_user(&question, QuestionResponse::No)?.is_yes();
                }

                // Show warning if the not symlinking but package was previously symlinked
                if should_set_active && installed_package.symlinked && !should_symlink {
                    warning!(
                        "The new active package version will not be symlinked, while the previously active version was symlinked. The package will not be automatically findable by your system anymore"
                    );
                }
            }
        }

        // If package is installed successfully, set it to active
        if should_set_active {
            Symlinker::new(self.config).set_active(self.register, package_id, should_symlink)?;
        }

        Ok(())
    }

    /// Executes the test for the given package if it exists.
    fn execute_test(
        &self,
        package_id: &PackageId,
        install_meta: &InstallMeta,
        install_directory: &Path,
        script_args: &HashMap<&str, &str>,
        target: &PackageTarget,
        dependencies: Vec<&InstalledPackageVersion>,
    ) -> Result<()> {
        // Download and run test script if it exists
        let script_path = install_meta.version_metadata.get_test_script_path(&install_meta.target_bounds)?;
        let download = scripts::download_script(self.repository_manager, &script_path, &package_id.name, &install_meta.repository_id);
        let script_file = match download {
            Ok(script_file) => script_file,
            Err(ScriptError::ScriptNotFound(_)) => {
                debug!("Test script not found, skipping execution");
                return Ok(());
            },
            Err(e) => return Err(e.into()),
        };

        let script_data = ScriptData::new(
            &script_file,
            &install_directory,
            package_id,
            self.config,
            script_args,
            self.options.verbose,
        );

        // Download external files necessary for testing
        let external_files = install_meta.version_metadata.external_test_files.iter().chain(&target.external_test_files);
        let mut read_files = Vec::new();
        for file in external_files {
            let file_content =
                self.repository_manager.read_file_bytes(&install_meta.repository_id, &install_meta.package_metadata.name, file)?;

            match file_content {
                Some(content) => read_files.push((file.to_pathbuf(), content)),
                None => {
                    warning!("Skipping test, because the required files could not be downloaded");
                    return Ok(());
                },
            }
        }

        // Only create a spinner when not verbose
        let message = format!("Testing {}", package_id.style());
        let spinner = match self.options.verbose {
            true => {
                println!("{message}");
                None
            },
            false => {
                let spinner = Spinner::new(message);
                spinner.show();
                Some(spinner)
            },
        };

        // Run script
        let script_env = ScriptEnv::new(&dependencies, install_directory, &target.test_requirements);
        match scripts::run_test_script(&script_data, &read_files, script_env) {
            Ok(_) => (),
            Err(ScriptError::ScriptEnvError(ScriptEnvError::RequirementNotSatisfied(requirement))) => {
                warning!(
                    "Skipping test, because requirement '{requirement}' is not satisfied.\n{}",
                    requirement.get_not_satisfied_message()
                );
            },
            Err(e) => return Err(e.into()),
        }

        // Finish spinner if it was created
        if let Some(spinner) = spinner {
            spinner.finish();
        }

        Ok(())
    }

    /// Rolls back the changes made by the installation of the given package id.
    fn rollback(&mut self, package_id: &PackageId, state: Option<(bool, Version)>) -> Result<()> {
        println!("Executing rollback for {}", package_id.style());

        // Revert symlink and active version states
        if let Some(state) = &state {
            let original_active_version = PackageId::new(package_id.name.clone(), state.1.clone());
            Symlinker::new(self.config).set_active(self.register, &original_active_version, state.0)?;

            println!("Symlink state reset to {}", state.0);
            println!("Active version reset to {}", state.1.style());
        }

        // Try to run the uninstall script (don't return if it fails)
        if let Some(package_version) = self.register.get_package_version(package_id) {
            _ = self.run_uninstall_script(package_id, &package_version.install_path);
        }

        // Remove from register
        self.register.remove_package_version(package_id);
        self.register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        let mut directory = self.config.prefix_directory.join("packages").join(&package_id.name);
        let mut metadata_directory = self.config.prefix_directory.join("metadata").join(&package_id.name);
        if state.is_some() {
            directory = directory.join(package_id.version.to_string());
            metadata_directory = metadata_directory.join(package_id.version.to_string());
        }

        Symlinker::new(self.config).remove_package_symlinks(&directory)?;

        // Remove the dependency symlinks if they exist
        let dependency_directory_path = self.config.prefix_directory.join("dependencies").join(package_id.to_string());
        if dependency_directory_path.exists() {
            fs::remove_dir_all(&dependency_directory_path).err_with_path("remove dirs", &dependency_directory_path)?;
        }

        // Remove (metadata) files
        if fs::exists(&directory).err_with_path("check existence of", &directory)? {
            fs::remove_dir_all(&directory).err_with_path("remove dirs", &directory)?;
        }

        if metadata_directory.exists() {
            fs::remove_dir_all(&metadata_directory).err_with_path("remove dirs", &metadata_directory)?;
        }

        Ok(())
    }

    /// Removes the build dependencies recursively. There are early returns to make sure that the
    /// package is not removed if it was already installed, is not installed anymore or is a dependency.
    fn remove_build_dependencies(&mut self, node_index: usize, tree: &InstallTree) -> Result<Vec<PackageId>> {
        let node = tree.get_node_by_index(node_index).expect("Expected node to exist");

        // Return early if the node value is `None` (meaning that the package was already installed)
        if node.get_value().is_none() {
            return Ok(Vec::new());
        }

        // Return early if the package doesn't exist (removed in earlier iteration) or if it's a dependency
        let optional_id = &OptionalPackageId::from(node.get_package_id().clone());
        if self.register.get_package_version(node.get_package_id()).is_none() || self.register.is_dependency(optional_id) {
            return Ok(Vec::new());
        }

        // Keep track of uninstall packages
        let mut uninstalled = Vec::new();

        // Don't remove the package if it's the root
        if node_index != 0 {
            uninstalled.extend(self.uninstall(optional_id)?);
        }

        for child in node.get_children() {
            uninstalled.extend(self.remove_build_dependencies(*child, tree)?);
        }

        Ok(uninstalled)
    }

    /// Uninstalls a package version if specified, otherwise it will uninstall the entire package directory (after
    /// asking the user if this is the intended behaviour).
    /// Returns a `Vec<PackageId>` from the uninstalled packages if successful.
    /// Returns an `InstallerError::PermissionsError` error if the current user doesn't have the correct permissions
    /// or an `InstallerError::DependencyError` error if the given package is a dependency.
    pub fn uninstall(&mut self, optional_id: &OptionalPackageId) -> Result<Vec<PackageId>> {
        // Check if we can write to the prefix directory
        if !self.can_write_prefix_dir()? {
            return Err(InstallerError::PermissionsError);
        }

        // Check if the current package to delete is a dependency, if so, give dependency error
        if self.register.is_dependency(optional_id) {
            return Err(InstallerError::DependencyError {
                package_name: optional_id.name.clone(),
            });
        }

        // This determines the directory to remove. If there are multiple versions and the version is
        // specified only the specified version directory will be deleted. The entire package directory
        // is deleted if the version isn't specified or if the package directory only contains one version.
        let uninstalled = match optional_id.versioned() {
            Some(package_id) => self.uninstall_single(package_id)?,
            None => self.uninstall_all(&optional_id.name)?,
        };

        Ok(uninstalled)
    }

    /// Uninstalls a specific package. If it is the only installed version the entire package directory is removed as well.
    /// Returns a `Vec<PackageId>` from the uninstalled packages if successful.
    /// Return an `InstallerError::PackageNotFound` error if a package cannot be found. Contains an `InstallerError::UnreachableError`
    /// which as its name suggests should be unreachable.
    fn uninstall_single(&mut self, package_id: PackageId) -> Result<Vec<PackageId>> {
        // Return an existError if the package to uninstall doesn't exist
        if self.register.get_package_version(&package_id).is_none() {
            return Err(InstallerError::PackageNotFound {
                package_name: package_id.name,
                version: Some(package_id.version),
            });
        }

        // Remove entire package directory if there is only one version, otherwise only remove the package version directory
        let installed_versions = self.register.get_all_package_versions(&package_id.name).len();
        let directory = match installed_versions {
            1 => self.config.prefix_directory.join("packages").join(&package_id.name),
            _ => self.config.prefix_directory.join("packages").join(&package_id.name).join(package_id.version.to_string()),
        };

        let local_metadata_path = match installed_versions {
            1 => self.config.prefix_directory.join("metadata").join(&package_id.name),
            _ => self.config.prefix_directory.join("metadata").join(&package_id.name).join(package_id.version.to_string()),
        };

        let installed_package = match self.register.get_package(&package_id.name) {
            Some(package) => package,
            None => {
                return Err(InstallerError::UnreachableError {
                    msg: "Package cannot be found even though it was found before".to_string(),
                });
            },
        };

        // Get installed package version
        let installed_package_version = match installed_package.get_package_version(&package_id.version) {
            Some(installed_package_version) => installed_package_version,
            None => {
                return Err(InstallerError::UnreachableError {
                    msg: "Package version cannot be found even though it was found before".to_string(),
                });
            },
        };

        // These values are cloned, so we can remove the package from the register first
        let symlinked = installed_package.symlinked;
        let active_version = installed_package.active_version.clone();
        let install_path = installed_package_version.install_path.clone();

        // Change active package when uninstalled package is currently active
        // Do this before register removal, so the active version doesn't reference a package that doesn't exist anymore
        if active_version == package_id.version {
            let mut other_versions = self.register.get_all_package_versions(&package_id.name);
            other_versions.retain(|x| x.package_id.version != package_id.version);
            other_versions.sort_by_key(|x| &x.package_id.version);

            if let Some(newest) = other_versions.last() {
                println!("Set active package to version {}", newest.package_id.style());
                Symlinker::new(self.config).set_active(self.register, &newest.package_id.clone(), symlinked)?;
            }
        }

        // Run uninstall script (Last action before package is broken by uninstall)
        self.run_uninstall_script(&package_id, &install_path)?;

        // Remove package from the register first, so the register has the correct state
        debug!("Removing {} from the package register", package_id.style());
        self.register.remove_package_version(&package_id);
        self.register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        // Check if the package is the active version and symlinked
        // Remove these symlinks first so the package is harder to use before it reaches a half state during the uninstall
        if active_version == package_id.version && symlinked {
            io::remove_symlinks(&self.config.prefix_directory, &directory)?;
        }

        // Remove the dependency symlinks if they exist
        let dependency_directory_path = self.config.prefix_directory.join("dependencies").join(package_id.to_string());
        if fs::exists(&dependency_directory_path).err_with_path("check existence of", &dependency_directory_path)? {
            fs::remove_dir_all(&dependency_directory_path).err_with_path("remove dirs", &dependency_directory_path)?;
        }

        // Delete the determined directory
        debug!("Removing the package directory: {}", directory.display());
        fs::remove_dir_all(&directory).err_with_path("remove dirs", &directory)?;

        // Remove local metadata
        debug!("Removing the local metadata directory: {}", local_metadata_path.display());
        fs::remove_dir_all(&local_metadata_path).err_with_path("remove dirs", &directory)?;

        Ok(vec![package_id])
    }

    /// Uninstalls an entire package directory. The user is first asked if this is
    /// the intended behaviour (this is skipped if only one version exists).
    /// Returns a `Vec<PackageId>` from the uninstalled packages if successful.
    /// Returns an `InstallerError::PackageNotFound` error if the package cannot be found.
    fn uninstall_all(&mut self, package_name: &PackageName) -> Result<Vec<PackageId>> {
        let installed_versions = self.register.get_all_package_versions(package_name);

        // Ask the user if he/she wants to continue when version isn't specified and there are multiple versions installed
        let question = "Version is not specified, do you wish to uninstall all versions of this package?";
        if installed_versions.len() > 1 && ask_user(question, QuestionResponse::No)?.is_no_or_invalid() {
            return Err(InstallerError::InstallationCanceled {
                reason: format!("Prevent uninstall of all {} versions", package_name.style()),
            });
        }

        let installed_package = match self.register.get_package(package_name) {
            Some(package) => package,
            None => {
                return Err(InstallerError::PackageNotFound {
                    package_name: package_name.clone(),
                    version: None,
                });
            },
        };

        // Path to the package directory
        let directory = self.config.prefix_directory.join("packages").join(package_name);

        let packages: Vec<PackageId> = installed_versions.iter().map(|p| p.package_id.clone()).collect();
        let symlinked = installed_package.symlinked;

        // Run uninstall scripts for all versions (Last action before package is broken by uninstall)
        for package_id in &packages {
            // Run uninstall script
            let install_path =
                self.config.prefix_directory.join("packages").join(package_id.name.to_string()).join(package_id.version.to_string());
            self.run_uninstall_script(package_id, &install_path)?;
        }

        // Delete the installed package from the register first, so the register has the correct state
        debug!("Removing {} from the package register", package_name.style());
        self.register.remove_package(package_name);
        self.register.save_to(&PackageRegister::get_path(&self.config.prefix_directory))?;

        // Remove symlinks if the package was symlinked (this includes the active symlink)
        // Remove these symlinks first so the package is harder to use before it reaches a half state during the uninstall
        if symlinked {
            debug!("Unlinking {}", package_name.style());
            io::remove_symlinks(&self.config.prefix_directory, &directory)?;
        }

        // Remove the dependency symlinks for all packages
        for package_id in &packages {
            let dependency_directory_path = self.config.prefix_directory.join("dependencies").join(package_id.to_string());
            if fs::exists(&dependency_directory_path).err_with_path("check existence of", &dependency_directory_path)? {
                fs::remove_dir_all(&dependency_directory_path).err_with_path("remove dirs", &dependency_directory_path)?;
            }
        }

        if let Some(directory) = directory.to_str() {
            debug!("Removing the package directory: {directory}");
        }
        fs::remove_dir_all(&directory).err_with_path("remove dirs", &directory)?;

        // Remove local metadata
        let local_metadata_path = self.config.prefix_directory.join("metadata").join(package_name);
        debug!("Removing the local metadata directory: {}", local_metadata_path.display());
        fs::remove_dir_all(&local_metadata_path).err_with_path("remove dirs", &directory)?;

        Ok(packages)
    }

    /// Downloads and runs the uninstall script of a given package.
    /// Could return an `InstallerError`.
    fn run_uninstall_script(&self, package_id: &PackageId, install_path: &Path) -> Result<()> {
        let local_meta_handler = LocalMetaHandler::new(&self.config.prefix_directory).get_package(package_id);
        let local_metadata = local_meta_handler.read_metadata()?;

        // Copy uninstall script to tempfile if it exists
        let script_text = match local_meta_handler.read_uninstall_script() {
            Ok(script_text) => script_text,
            Err(LocalMetadataError::LocalMetadataFileNotFound { .. }) => {
                debug!("Skipping uninstall script execution since metadata does not define it");
                return Ok(());
            },
            Err(e) => return Err(e.into()),
        };
        let script_file = scripts::write_script_to_tempfile(&script_text)?;

        // Run script
        let script_args = local_metadata.script_args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let script_data = ScriptData::new(
            &script_file,
            &install_path,
            package_id,
            self.config,
            &script_args,
            self.options.verbose,
        );

        let message = format!("Executing uninstall script of {}", package_id.style());

        // Only show spinner when not verbose
        if self.options.verbose {
            println!("{message}");
            scripts::run_uninstall_script(&script_data)?;
            return Ok(());
        }

        // Run script with spinner shown
        let spinner = Spinner::new(message);
        spinner.show();
        scripts::run_uninstall_script(&script_data)?;
        spinner.finish();

        Ok(())
    }

    /// Checks if the Packit prefix directory is writable. Return true if it is, false otherwise.
    /// Could return a `PermissionError` error.
    fn can_write_prefix_dir(&self) -> Result<bool> {
        Ok(permissions::is_writable(&self.config.prefix_directory)?)
    }

    /// Updates a package to a newer version.
    /// Returns a `PackageId` from the updated package if successful, `None` in case the package is already up-to-date.
    /// Returns an `InstallerError::VersionTooLowError` if the old version is newer then the given new version.
    pub fn update(&mut self, optional_id: &OptionalPackageId, new_version: &Version) -> Result<Option<PackageId>> {
        // Check if the new version of the package already exists
        if self.register.get_package_version(&PackageId::new(optional_id.name.clone(), new_version.clone())).is_some() {
            return Ok(None);
        }

        let old_package = self.get_specific_package_update(optional_id)?;
        let new_package_id = PackageId::new(old_package.package_id.name.clone(), new_version.clone());

        // Check if the new version is lower then the current
        if old_package.package_id.version > *new_version {
            return Err(InstallerError::VersionTooLowError {
                new_version: new_version.clone(),
            });
        }

        // Check if the new version still satisfies all dependents
        let mut dependents = HashSet::new();
        let mut unsatisfied_dependents = HashSet::new();
        for dependent in &old_package.dependents {
            // Retrieve local metadata of dependent
            let local_meta_handler = LocalMetaHandler::new(&self.config.prefix_directory).get_package(dependent);
            let local_metadata = local_meta_handler.read_metadata()?;
            let Some(dependency) = local_metadata.dependencies.iter().find(|x| *x.get_name() == old_package.package_id.name) else {
                warning!(
                    "Dependent {} is not a dependent of {} even though it should be",
                    dependent.style(),
                    old_package.package_id.style()
                );
                continue;
            };

            // Check if the dependent is satisfied with the new version
            if dependency.satisfied(&new_package_id.name, new_version) {
                dependents.insert(dependent.clone());
                continue;
            }

            // If not satisfied, add to unsatisfied list
            unsatisfied_dependents.insert(dependent.clone());
            if unsatisfied_dependents.len() > 1 {
                continue;
            }

            // Ask user to keep both versions after first unsatisfied dependency is found
            let question = "Could not update, because the current version has dependents. Do you wish to install the newer version while keeping the older version as well?";
            if ask_user(question, QuestionResponse::Yes)?.is_no() {
                return Err(InstallerError::SatisfyError {
                    new_version: new_version.clone(),
                });
            }
        }

        // Use the old package reference before another borrow from self.install
        // Clone to avoid borrowing issues
        let old_package_id = old_package.package_id.clone();

        // Install the newer packager first
        self.install(&new_package_id.clone().into())?;

        // Update dependents to use the new package version
        let symlinker = Symlinker::new(self.config);
        for dependent_id in &dependents {
            symlinker.switch_dependency(self.register, dependent_id, &old_package_id, new_package_id.version.clone())?;
        }

        // Set the active and symlinked state for the new package (to the old package state)
        let package = self.register.get_package(&old_package_id.name).expect("Expected old package to still exist");
        if package.active_version == *new_version {
            symlinker.set_active(self.register, &new_package_id, package.symlinked)?;
        }

        print!("The new package version {} has been successfully installed", new_version.style());

        // Only uninstall the package if the old package no longer has dependents
        let old_package = self.register.get_package_version_mut(&old_package_id).expect("Expected old package to still exist");
        if old_package.dependents.is_empty() {
            println!(", uninstalling the old version now");
            self.uninstall(&old_package_id.into())?;
        } else {
            println!(", keeping old version because it still has dependents");
        }

        Ok(Some(new_package_id))
    }

    /// Gets a specific installed package version. If a version is specified that version is used.
    /// If the version is not specified, but only one version exists, then that version is used.
    /// When multiple versions are installed the latest version is returned.
    /// Returns an `InstallerError::PackageNotFound` if the package cannot be found or an
    /// `InstallerError::InstallationCanceled` if the user chooses to cancel the update.
    fn get_specific_package_update(&self, optional_id: &OptionalPackageId) -> Result<&InstalledPackageVersion> {
        // Use the specified version if it exists
        if let Some(package_id) = optional_id.versioned() {
            return self.register.get_package_version(&package_id).ok_or(InstallerError::PackageNotFound {
                package_name: package_id.name,
                version: Some(package_id.version),
            });
        }

        // Get installed versions
        let installed_versions = self.register.get_all_package_versions(&optional_id.name);
        let latest_installed_version = match installed_versions.iter().max_by_key(|p| &p.package_id.version) {
            Some(latest) => latest,
            None => {
                return Err(InstallerError::PackageNotFound {
                    package_name: optional_id.name.clone(),
                    version: None,
                });
            },
        };

        if installed_versions.len() > 1 && optional_id.version.is_none() {
            let question = format!(
                "Multiple versions of {} are installed, the latest version {} will be updated, do you wish to continue?",
                optional_id.name.style(),
                latest_installed_version.package_id.version.style()
            );
            if ask_user(&question, QuestionResponse::Yes)?.is_no_or_invalid() {
                return Err(InstallerError::InstallationCanceled {
                    reason: "Latest version may not be used, but version not specified".to_string(),
                });
            }
        }

        Ok(*latest_installed_version)
    }

    /// Gets the packages which could be updated.
    /// Note that it doesn't take into account package dependencies.
    /// Returns a list of packages which could be updated or a `RepositoryError`.
    pub fn get_updatables(&self) -> Result<Vec<PackageId>> {
        let mut updatables = Vec::new();
        for (package_name, package) in self.register.iterate_packages() {
            let (repository_id, package_meta) = self.repository_manager.read_package(package_name)?;
            let latest_available_version =
                self.repository_manager.read_latest_supported_version(&repository_id, &package_meta, &Target::current())?;

            // Get the latest installed version
            let latest_installed_version = package.versions.keys().max().expect("Expected a latest installed version");

            // Check if the latest version exists
            if latest_available_version.version == *latest_installed_version {
                continue;
            }

            updatables.push(PackageId::new(package_name.clone(), latest_installed_version.clone()));
        }

        Ok(updatables)
    }
}
