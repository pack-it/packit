// SPDX-License-Identifier: GPL-3.0-only
mod checksum;
mod common;
mod index;
mod license;
mod location;
mod package;
mod package_target;
mod package_version;
mod prebuilds;
mod repository;
mod requirement;
mod source;
mod target_bounds;

pub use self::repository::RepositoryMeta;

pub use self::package::PackageMeta;

pub use self::package_target::PackageTarget;
pub use self::package_version::PackageVersionMeta;

pub use self::prebuilds::PrebuildFileId;
pub use self::prebuilds::PrebuildFileMeta;
pub use self::prebuilds::PrebuildMeta;
pub use self::prebuilds::PrebuildsList;

pub use self::checksum::Checksum;
pub use self::common::Script;

pub use self::common::Date;
pub use self::common::DeprecationInfo;
pub use self::common::FileSize;

pub use self::location::Location;
pub use self::location::PathLocation;

pub use self::source::Patch;
pub use self::source::Source;
pub use self::source::Sources;

pub use self::index::IndexMeta;

pub use self::license::LicenseIdentifier;
pub use self::license::Licenses;

pub use self::target_bounds::TargetAddition;
pub use self::target_bounds::TargetBounds;

pub use self::requirement::Requirement;
#[expect(unused_imports)]
pub use self::requirement::RequirementError;

#[cfg(test)]
pub use package::tests as package_meta_tests;
