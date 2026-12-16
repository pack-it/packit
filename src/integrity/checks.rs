// SPDX-License-Identifier: GPL-3.0-only

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Check {
    Permissions,
    ConfigExistence,
    ConfigSyntax,
    RegisterExistence,
    RegisterSyntax,
    StrayDirectory,
    RegisterConsistency,
    StorageConsistency,
    LocalMetadataExistence,
    MissingLink,
    ForbiddenLink,
    InvalidActive,
    MissingDependencies,
    InvalidDependencies,
    MissingDependents,
    InvalidDependents,
    DependencyTree,
    MissingDependencySymlinks,
    InvalidFiles,
    Alterations,
    Test,
    PackitGroup,
}

// The order in which the initial checks should happen
pub const INITIAL_CHECKS: [Check; 5] = [
    Check::Permissions,
    Check::ConfigExistence,
    Check::ConfigSyntax,
    Check::RegisterExistence,
    Check::RegisterSyntax,
];

// The order in which checks should happen
pub const CHECKS: [Check; 17] = [
    Check::StrayDirectory,
    Check::RegisterConsistency, // Before checks with packages, because the packages are retrieved from the register
    Check::StorageConsistency,  // Before symlink checks, because a missing package would also trigger a missing symlink check
    Check::LocalMetadataExistence,
    // TODO: LocalMetadataCorrectness
    Check::ForbiddenLink,
    Check::MissingLink,
    Check::InvalidActive, // TODO: Split into two parts (register part and storage part)
    Check::MissingDependencies,
    Check::InvalidDependencies,
    Check::MissingDependents,
    Check::InvalidDependents,
    Check::DependencyTree, // TODO: There either needs to be an extra like this for the dependents, or we combine all these dependency checks into one
    Check::MissingDependencySymlinks,
    Check::InvalidFiles,
    Check::Alterations,
    Check::Test,
    Check::PackitGroup, // Done last, because there is no fix yet
];

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn intial_check_duplicates() {
        let mut seen = HashSet::new();
        for check in INITIAL_CHECKS {
            assert!(!seen.contains(&check));
            seen.insert(check);
        }
    }

    #[test]
    fn check_duplicates() {
        let mut seen = HashSet::new();
        for check in CHECKS {
            assert!(!seen.contains(&check));
            seen.insert(check);
        }
    }

    #[test]
    fn overlapping_checks() {
        let initial_checks = HashSet::from(INITIAL_CHECKS);
        let checks = HashSet::from(CHECKS);
        assert!(initial_checks.is_disjoint(&checks));
    }
}
