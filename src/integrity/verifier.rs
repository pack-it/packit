// SPDX-License-Identifier: GPL-3.0-only
use crate::{
    cli::display::logging::{debug, warning},
    config::Config,
    installer::types::{OptionalPackageId, PackageId},
    integrity::{
        Issue,
        checks::{CHECKS, Check, INITIAL_CHECKS},
        error::{Result, VerifierError},
        repairer, verifier_checks,
    },
    register::package_register::PackageRegister,
    repositories::manager::RepositoryManager,
};

/// Verifier that scans the Packit environment for issues.
pub struct Verifier {
    optional_ids: Vec<OptionalPackageId>,
    expanded_ids: Vec<PackageId>,
    current_check: usize,
    issues_found: u32,
}

impl Verifier {
    /// Creates a new verifier.
    pub fn new(optional_ids: Vec<OptionalPackageId>) -> Self {
        Self {
            optional_ids,
            expanded_ids: Vec::new(),
            current_check: 0,
            issues_found: 0,
        }
    }

    /// Gets the next check result.
    /// Returns and `Issue` if an issue is found, `None` if no issues are found.
    pub fn next_check(&mut self) -> Result<Option<Issue>> {
        let check = match INITIAL_CHECKS.get(self.current_check) {
            Some(check) => check,
            None => match CHECKS.get(self.current_check - INITIAL_CHECKS.len()) {
                Some(check) => check,
                None => return Ok(None),
            },
        };

        // Increase current issue
        self.current_check += 1;

        debug!("Performing check '{check:?}'");

        let issue = self.match_check(check)?;

        if issue.is_some() {
            self.issues_found += 1;
        }

        Ok(issue)
    }

    /// Matches the check type and executes the corresponding check.
    /// Returns an `Issue` if an issue is found, `None` otherwise.
    fn match_check(&mut self, check: &Check) -> Result<Option<Issue>> {
        match check {
            Check::Permissions => return verifier_checks::initial::check_permissions(),
            Check::ConfigExistence => return verifier_checks::initial::check_config_existence(),
            Check::ConfigSyntax => return verifier_checks::initial::check_config_syntax(),
            Check::RegisterExistence => return verifier_checks::initial::check_register_existence(),
            Check::RegisterSyntax => return verifier_checks::initial::check_register_syntax(),

            _ => {},
        };

        // Make sure that all the initial checks have been done before loading the packit files
        if self.current_check < INITIAL_CHECKS.len() {
            return Err(VerifierError::UnreachableError {
                msg: "Tried to load packit files before all initial checks were done".to_string(),
            });
        }

        // These must be loaded every iteration, because the files could have changed in a fix
        let config = Config::from(&Config::get_default_path())?;
        let register_dir = PackageRegister::get_path(&config.prefix_directory);
        let register = PackageRegister::from(&register_dir)?;
        let packages = self.get_packages(&register)?;

        match check {
            Check::StrayDirectory => verifier_checks::general::check_stray_directories(&config),
            Check::RegisterConsistency => verifier_checks::package::check_register_consistency(&register, &config),
            Check::StorageConsistency => verifier_checks::package::check_storage_consistency(packages, &config),
            Check::LocalMetadataExistence => verifier_checks::package::check_local_metadata_existence(packages, &config),
            Check::ForbiddenLink => verifier_checks::package::check_forbidden_link(packages, &register, &config),
            Check::MissingLink => verifier_checks::package::check_missing_link(packages, &register, &config),
            Check::InvalidActive => {
                verifier_checks::package::check_invalid_active(&packages.iter().map(|p| p.name.clone()).collect(), &register, &config)
            },
            Check::MissingDependencies => verifier_checks::package::check_missing_dependencies(packages, &register, &config),
            Check::InvalidDependencies => verifier_checks::package::check_invalid_dependencies(packages, &register, &config),
            Check::MissingDependents => Ok(verifier_checks::package::check_missing_dependents(packages, &register)),
            Check::InvalidDependents => Ok(verifier_checks::package::check_invalid_dependents(packages, &register)),
            Check::DependencyTree => Ok(verifier_checks::package::check_dependency_tree(packages, &register)),
            Check::MissingDependencySymlinks => verifier_checks::package::check_missing_dir_dependencies(packages, &register, &config),
            Check::InvalidFiles => verifier_checks::general::check_invalid_files(packages, &register, &config),
            Check::Alterations => verifier_checks::package::check_alterations(packages, &register, &config),
            Check::Test => verifier_checks::package::check_test(packages, &register, &config),
            Check::PackitGroup => verifier_checks::general::check_packit_group(&config),

            _ => Err(VerifierError::UnreachableError {
                msg: "The given check has not been implemented".to_string(),
            }),
        }
    }

    /// Fixes the given issue by executing the fix for that issue.
    pub fn fix(&mut self, issue: Issue) -> Result<()> {
        match &issue {
            Issue::IncorrectPermissions(directories) => return repairer::initial::fix_unwritable_directories(directories),
            Issue::MissingConfig => return repairer::initial::fix_missing_config(),
            Issue::BrokenConfig => return repairer::initial::fix_broken_config(),
            Issue::MissingRegister => return repairer::initial::fix_missing_register(),
            Issue::BrokenRegister => return repairer::initial::fix_broken_register(),

            _ => {},
        }

        // These must be loaded every iteration, because the files could have changed in a fix
        let config = Config::from(&Config::get_default_path())?;
        let register_dir = PackageRegister::get_path(&config.prefix_directory);
        let mut register = PackageRegister::from(&register_dir)?;
        let manager = RepositoryManager::new(&config);

        match issue {
            Issue::StrayDirectories(strays) => repairer::general::fix_stray_directories(strays)?,
            Issue::InconsistentRegister(missing) => {
                repairer::package::fix_inconsistent_register(missing, &mut register, &config, &manager)?
            },
            Issue::InconsistentStorage(missing) => repairer::package::fix_inconsistent_storage(missing, &mut register, &config, &manager)?,
            Issue::MissingLocalMetadata(missing) => {
                repairer::package::fix_missing_local_metadata(missing, &mut register, &config, &manager)?
            },
            Issue::MissingLinks(missing) => repairer::package::fix_missing_links(missing, &mut register, &config)?,
            Issue::ForbiddenLink(forbidden) => repairer::package::fix_forbidden_link(forbidden, &mut register, &config)?,
            Issue::InvalidActive(invalid) => repairer::package::fix_invalid_active(invalid, &mut register, &config)?,
            Issue::MissingDependencies(missing) => repairer::package::fix_missing_dependencies(missing, &mut register, &manager)?,
            Issue::InvalidDependencies(invalid) => repairer::package::fix_invalid_dependencies(invalid, &mut register)?,
            Issue::MissingDependents(missing) => repairer::package::fix_missing_dependents(missing, &mut register),
            Issue::InvalidDependents(invalid) => repairer::package::fix_invalid_dependents(invalid, &mut register),
            Issue::BrokenTree(missing) => repairer::package::fix_broken_tree(missing, &mut register, &config, &manager)?,
            Issue::MissingDependencySymlinks(missing) => repairer::package::fix_missing_dir_dependencies(missing, &config)?,
            Issue::InvalidFiles(invalid) => repairer::general::fix_invalid_files(&invalid)?,
            Issue::AlteredPackage(altered) => repairer::package::try_reinstall(altered, &mut register, &manager, &config)?,
            Issue::FailedTest(failing) => repairer::package::try_reinstall(failing, &mut register, &manager, &config)?,
            Issue::MissingPackitGroup => warning!("Fix not executed, because the issue fix is not yet implemented"),

            _ => {
                let msg = "No fix has been implemented for this issue".to_string();
                return Err(VerifierError::UnreachableError { msg });
            },
        }

        // Save changes made to register
        register.save_to(&PackageRegister::get_path(&config.prefix_directory))?;

        Ok(())
    }

    /// Gets the packages that should be checked, if no packages were given it will get them with the register.
    /// Note that we don't know if the register has been adjusted, so we need to get it for every check.
    /// Also note that we use the register to get the packages. The `RegisterConsistency` check has to have run
    /// before this, so all possible found packages are in the register and checked in other following checks that
    /// need the packages.
    fn get_packages(&mut self, register: &PackageRegister) -> Result<&Vec<PackageId>> {
        if self.optional_ids.is_empty() {
            // First set the field, so we can return a reference
            self.expanded_ids = register.iterate_all().map(|p| p.package_id.clone()).collect();
            return Ok(&self.expanded_ids);
        }

        if self.expanded_ids.is_empty() {
            self.expanded_ids = register.expand_optional_ids(&self.optional_ids)?;
        };

        Ok(&self.expanded_ids)
    }

    /// Get the number of issues found.
    pub fn issues_found(&self) -> u32 {
        self.issues_found
    }

    /// Reverses the checks counter by 1. Except if the current is 0.
    pub fn reverse_check(&mut self) {
        if self.current_check > 0 {
            self.current_check -= 1;
        }
    }

    /// Gets the current check index.
    pub fn get_check_index(&self) -> usize {
        self.current_check
    }

    /// Gets the number of checks.
    pub fn get_check_length(&self) -> usize {
        INITIAL_CHECKS.len() + CHECKS.len()
    }
}
