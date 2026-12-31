// SPDX-License-Identifier: GPL-3.0-only
use bytes::Bytes;
use colored::Colorize;
use std::{
    collections::VecDeque,
    fs::{self, DirEntry},
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use url::Url;

use crate::{
    builder::{
        BinaryPatcher, BuildEnv,
        error::{BuilderError, Result},
    },
    cli::display::{
        self, ProgressBar, Spinner,
        logging::{debug, warning},
        styled::Styled,
    },
    config::Config,
    installer::{
        install_tree::InstallMeta,
        scripts::{self, ScriptData},
        types::PackageId,
        unpack::{ArchiveExtension, unpack},
    },
    register::package_register::PackageRegister,
    repositories::{
        manager::RepositoryManager,
        types::{Checksum, Location, Patch, Source},
    },
    utils::{io, ioerror::IOResultExt, patches, reading::ReadExt, requests},
};

/// The list of automatically detected license files
const LICENSE_FILE_NAMES: &[&str] = &["license", "licence", "copying", "notice", "copyright"];

/// The list of automatically detected license file extensions
#[rustfmt::skip]
const LICENSE_FILE_EXTENSIONS: &[&str] = &[
    ".txt", ".md", ".markdown", ".mdown", ".mkdn", ".textile", ".rdoc", ".org", ".creole",
    ".mediawiki", ".wiki", ".rst", ".asciidoc", ".adoc", ".asc", ".pod",
];

/// The builder of Packit, managing the building of packages.
pub struct Builder<'a> {
    config: &'a Config,
    register: &'a mut PackageRegister,
    repository_manager: &'a RepositoryManager<'a>,
    verbose: bool,
    execute_build_test: bool,
    pause_build: bool,
}

impl<'a> Builder<'a> {
    /// Creates a new `Builder`.
    pub fn new(
        config: &'a Config,
        register: &'a mut PackageRegister,
        repository_manager: &'a RepositoryManager,
        verbose: bool,
        execute_build_test: bool,
        pause_build: bool,
    ) -> Self {
        Self {
            config,
            register,
            repository_manager,
            verbose,
            execute_build_test,
            pause_build,
        }
    }

    /// Builds a package from the given metadata.
    /// Returns a `BuilderError::MissingDependencyError` if a dependency is missing,
    /// a `BuilderError::RequestUnsuccessful` if a request was unsuccessful or
    /// a `BuilderError::ChecksumError` if the checksums don't match.
    pub fn build(&self, install_meta: &InstallMeta, destination_dir: impl AsRef<Path>) -> Result<()> {
        let package_name = &install_meta.package_metadata.name;
        let version = &install_meta.version_metadata.version;
        let package_id = PackageId::new(package_name.clone(), version.clone());
        let target = install_meta.version_metadata.get_target(&install_meta.target_bounds)?;

        let mut installed_dependencies = Vec::new();
        let mut installed_build_dependencies = Vec::new();

        // Check if the normal dependencies are installed and get installed package for each dependency.
        let dependencies = install_meta.version_metadata.dependencies.iter().chain(target.dependencies.iter());
        for dependency in dependencies {
            if let Some(package) = self.register.get_latest_satisfying_package(dependency) {
                installed_dependencies.push(package);

                continue;
            }

            // Return error to indicate the dependency is not installed yet
            return Err(BuilderError::MissingDependencyError {
                dependency_type: "normal".into(),
                package_name: dependency.get_name().clone(),
            });
        }

        // Check if the build dependencies are installed and get installed package for each dependency.
        let build_dependencies = install_meta.version_metadata.build_dependencies.iter().chain(target.build_dependencies.iter());
        for build_dependency in build_dependencies {
            if let Some(package) = self.register.get_latest_satisfying_package(build_dependency) {
                installed_build_dependencies.push(package);

                continue;
            }

            // Return error to indicate the dependency is not installed yet
            return Err(BuilderError::MissingDependencyError {
                dependency_type: "build".into(),
                package_name: build_dependency.get_name().clone(),
            });
        }

        // Check if all build requirements are satisfied
        for requirement in &target.build_requirements {
            if !requirement.is_satisfied()? {
                return Err(BuilderError::MissingRequirementError {
                    requirement: requirement.clone(),
                });
            }
        }

        // Get source from the package version
        let source = install_meta.version_metadata.get_source(&install_meta.target_bounds)?;
        debug!("Source size: {}", source.size);

        // Create temp directory to build in
        let build_directory = TempDir::new().err_operation("create temp dir")?;

        // Download and write source and get inner build directory
        let source_directory = build_directory.path().join("source");
        let source_message = &package_id.style().to_string();
        let inner_build_directory =
            self.download_write_source(source, &install_meta.repository_id, &package_id, &source_directory, source_message)?;

        // Download and write assets, store inner asset directories
        let assets = install_meta.version_metadata.get_assets(&install_meta.target_bounds)?;
        let mut assets_info = Vec::new();
        for (asset_name, asset) in assets {
            let asset_directory = build_directory.path().join(format!("asset_{asset_name}"));

            let source_message = format!("asset {asset_name} of {}", package_id.style());
            let inner_asset_directory =
                self.download_write_source(asset, &install_meta.repository_id, &package_id, &asset_directory, &source_message)?;

            assets_info.push((asset, inner_asset_directory));
        }

        // Create build env
        let env = BuildEnv::new(
            &installed_dependencies,
            installed_build_dependencies,
            destination_dir.as_ref(),
            &target.build_requirements,
            build_directory.path(),
        );

        // Construct args for the build script
        let script_args = install_meta.version_metadata.get_script_args(&install_meta.target_bounds)?;

        // Download and run build script
        let script_path = install_meta.version_metadata.get_build_script_path(&install_meta.target_bounds)?;
        let script_path = scripts::download_script(self.repository_manager, &script_path, package_name, &install_meta.repository_id)?;
        let script_data = ScriptData::new(&script_path, &destination_dir, &package_id, self.config, &script_args, self.verbose);

        // Show build spinner
        let script_result;
        if !self.verbose {
            let styled_package = format!("{package_name}@{version}").bold().blue();
            let spinner_message = format!("Building {styled_package}");
            let spinner = Spinner::new(spinner_message);
            spinner.show();

            // Run build script
            script_result = scripts::run_build_script(&script_data, &inner_build_directory, env, self.execute_build_test);

            // Finish build spinner
            spinner.finish();
        } else {
            println!("Executing build script of {}", package_id.style());

            // Run build script
            script_result = scripts::run_build_script(&script_data, &inner_build_directory, env, self.execute_build_test);
        }

        // Wait before continuing when pause build is enabled
        if self.pause_build {
            if let Err(e) = &script_result {
                warning!("Build script execution returned an error: {e}");
            }

            println!("Paused building in '{}'", inner_build_directory.display());
            display::wait_for_continue()?;
        }

        // Propagate script result
        script_result?;

        // Copy license files of source
        let license_directory = destination_dir.as_ref().join("share").join("licenses").join(&install_meta.package_metadata.name);
        copy_license_files(&inner_build_directory, &license_directory, source)?;

        // Copy specified include license files of assets
        for (asset, inner_asset_directory) in assets_info {
            copy_include_license_files(&inner_asset_directory, &license_directory, asset)?;
        }

        // Patch binaries
        BinaryPatcher::new(self.config).patch_binaries_in(destination_dir.as_ref().to_path_buf(), &package_id, installed_dependencies)?;

        Ok(())
    }

    /// Downloads and writes the given source to the given destination directory.
    /// Applies specified patches and checks for file path escapes.
    fn download_write_source(
        &self,
        source: &Source,
        repository_id: &str,
        package_id: &PackageId,
        destination_dir: &Path,
        source_message: &str,
    ) -> Result<PathBuf> {
        let bytes = self.download_source(source, repository_id, package_id, source_message)?;

        // Only unpack if the source does not specify the skip_unpack option, write file otherwise
        if !source.skip_unpack {
            let extention = ArchiveExtension::from_path(&source.url.to_string());
            unpack(source_message, extention, bytes, destination_dir, true)?;
        } else {
            let file_name = match &source.url {
                Location::Url(url) => url.path_segments().and_then(|mut x| x.next_back()).unwrap_or("source_file").to_owned(),
                Location::Path(path) => path.to_string(),
            };

            let file_path = destination_dir.join(file_name);
            fs::write(&file_path, bytes).err_with_path("write", file_path)?;
        }

        // Find inner destination directory (a directory with more than just a single directory inside)
        let inner_destination_directory = find_inner_build_dir(destination_dir.to_path_buf())?;

        // Check if `license_include` does not escape the source directory
        for path in &source.license_include {
            let path = io::normalize_path(&inner_destination_directory.join(path));

            if !path.starts_with(destination_dir) {
                return Err(BuilderError::LicenseFilePathEscape);
            }
        }

        // Construct default apply directory for patches
        let mut apply_directory = inner_destination_directory.clone();
        if let Some(apply_in) = &source.apply_patches_in {
            apply_directory = apply_directory.join(PathBuf::from(apply_in));
        }

        // Apply patches
        for (id, patch) in source.get_sorted_patches() {
            let patch_bytes = self.download_patch(id, patch, package_id, repository_id, source_message)?;

            // Construct apply directory for this patch
            let apply_directory = match &patch.apply_in {
                Some(apply_in) => &apply_directory.join(PathBuf::from(apply_in)),
                None => &apply_directory,
            };

            // Apply patch
            patches::apply_patch(patch_bytes, apply_directory, destination_dir)?;

            println!("Applied patch '{id}' to {}", package_id.style());
        }

        Ok(inner_destination_directory)
    }

    /// Downloads a patch, either from the given url or from the repository. Shows a spinner during the download.
    fn download_patch(&self, id: u32, patch: &Patch, package_id: &PackageId, repository_id: &str, source_message: &str) -> Result<Bytes> {
        match &patch.url {
            Location::Url(url) => {
                let spinner_message = format!("Downloading patch {id} of {source_message} from '{}'", patch.url.to_string().cyan());
                let mut spinner = Spinner::new(spinner_message);
                spinner.show();

                let callback = |(alternative, _): (Option<&Url>, _)| {
                    let Some(alternative) = alternative else { return };

                    let message = format!(
                        "Downloading patch {id} of {source_message} from alternative '{}'",
                        alternative.to_string().cyan()
                    );
                    spinner.adjust_message(message);
                };

                let bytes = download_file(url, &patch.mirrors, &patch.checksum, callback, None)?;
                spinner.finish();

                Ok(bytes)
            },
            Location::Path(path) => {
                // Create download spinner
                let spinner_message = format!("Downloading patch {id} of {source_message} from repository '{repository_id}'");
                let spinner = Spinner::new(spinner_message);
                spinner.show();

                // Download patch file from the repository itself
                let file = self
                    .repository_manager
                    .read_file_bytes(repository_id, &package_id.name, path)?
                    .ok_or(BuilderError::RepositoryPatchNotFound)?;

                // Calculate the checksum
                let calculated_checksum = Checksum::from_bytes(&file);

                // Check equality of checksum
                if patch.checksum != calculated_checksum {
                    return Err(BuilderError::ChecksumError);
                }

                // Finish download spinner
                spinner.finish();

                Ok(file)
            },
        }
    }

    /// Downloads the source file of the package. Shows the download progress in a `ProgressBar` or a spinner if the source is a path.
    fn download_source(&self, source: &Source, repository_id: &str, package_id: &PackageId, source_message: &str) -> Result<Bytes> {
        let retrieve_message = format!("Retrieving {source_message} from '{}'", source.url.to_string().cyan());
        let full_message = format!("{retrieve_message}\nDownloading {source_message}");
        let mut progressbar = ProgressBar::new(source.size.0.into(), full_message);

        let callback = |(alternative, progress): (Option<&Url>, Option<usize>)| {
            if let Some(alternative) = alternative {
                let retrieve_message = format!("Retrieving {source_message} from alternative '{}'", alternative.to_string().cyan());
                progressbar.adjust_prefix(format!("{retrieve_message}\nDownloading {source_message}"));
            }

            if let Some(progress) = progress {
                progressbar.set_position(progress as u64);
            }
        };

        let size = source.size.0 as usize;

        // Retrieves the source bytes from the path if it's not a url
        match &source.url {
            Location::Url(url) => download_file(url, &source.mirrors, &source.checksum, callback, Some(size)),
            Location::Path(_) => self.download_repository_source_file(repository_id, package_id, callback, source),
        }
    }

    /// Downloads a file from the repository source. Checks against a checksum to make sure the bytes are correct.
    fn download_repository_source_file<F>(
        &self,
        repository_id: &str,
        package_id: &PackageId,
        mut callback: F,
        source: &Source,
    ) -> Result<Bytes>
    where
        F: FnMut((Option<&Url>, Option<usize>)),
    {
        let path = match &source.url {
            Location::Url(_) => panic!("Oh no, I'm a URL"),
            Location::Path(path) => path,
        };

        // Get source file from the repository itself
        let bytes = self.repository_manager.read_source_file(repository_id, package_id, path)?;
        let bytes = bytes.read_progress(Some(source.size.0 as usize), |x| callback((None, Some(x)))).err_operation("read source bytes")?;

        // Calculate the checksum
        let calculated_checksum = Checksum::from_bytes(&bytes);

        // Check equality of checksum
        if source.checksum != calculated_checksum {
            return Err(BuilderError::ChecksumError);
        }

        Ok(bytes)
    }
}

/// Downloads a file from the url, or one of the mirrors. Checks against a checksum and returns progress with a callback.
/// Note that it only returns progress in the callback when `size` is `Some`.
fn download_file<F>(url: &Url, mirrors: &[Url], checksum: &Checksum, mut callback: F, size: Option<usize>) -> Result<Bytes>
where
    F: FnMut((Option<&Url>, Option<usize>)),
{
    // Try to download from the main url
    let mut response = requests::get(url.clone()).map_err(BuilderError::RequestError);
    if let Ok(status_response) = &response
        && !status_response.status().is_success()
    {
        response = Err(BuilderError::RequestUnsuccessful(status_response.status()));
    }

    // Loop through mirrors for alternatives in case of error
    let mut mirrors = mirrors.iter();
    while response.is_err()
        && let Some(mirror) = mirrors.next()
    {
        // Call callback with new download url
        callback((Some(mirror), None));

        // Get response from alternative mirror
        response = requests::get(mirror.clone()).map_err(BuilderError::RequestError);

        // Check if the response itself is unsuccessful
        if let Ok(status_response) = &response
            && !status_response.status().is_success()
        {
            response = Err(BuilderError::RequestUnsuccessful(status_response.status()));
        }
    }

    let response = response?;

    // Get the bytes from the response
    let bytes = match size {
        Some(size) => response.read_progress(Some(size), |x| callback((None, Some(x)))).err_operation("read source bytes")?,
        None => response.bytes()?,
    };

    // Calculate the checksum
    let calculated_checksum = Checksum::from_bytes(&bytes);

    // Check equality of checksum
    if *checksum != calculated_checksum {
        return Err(BuilderError::ChecksumError);
    }

    Ok(bytes)
}

/// Copies license files from the original source into the destination directory.
/// Automatically detects license files via `find_license_files`.
fn copy_license_files(build_directory: &Path, destination_dir: &Path, source: &Source) -> Result<()> {
    // Copy all include paths first
    copy_include_license_files(build_directory, destination_dir, source)?;

    // Skip copying entirely if exclude `*` is specified
    if source.license_exclude.iter().any(|x| x == "*") {
        debug!("Skipping license file copying");
        return Ok(());
    }

    // Detect license files
    let found_files = find_license_files(build_directory, source)?;
    if found_files.is_empty() {
        debug!("Unable to find license files for package");
    }

    // Copy all found files
    for license_file in &found_files {
        // Check if file was already copied (for example using `license_include`)
        let destination_path = destination_dir.join(license_file.file_name());
        if destination_path.exists() {
            debug!("License file with same name is already copied, skipping file");
            continue;
        }

        // Check if path escapes build directory
        let path = io::normalize_path(&license_file.path());
        if !path.starts_with(build_directory) {
            debug!("License file is located outside of the build directory, skipping file");
            continue;
        }

        // If the file is a symlink, check if it was already included or escapes the directory
        let metadata = license_file.metadata().err_with_path("read metadata of", license_file.path())?;
        if metadata.is_symlink() {
            let destination = fs::read_link(license_file.path()).err_with_path("read link", license_file.path())?;
            let destination = match destination.starts_with("/") {
                true => destination,
                false => license_file.path().join("..").join(destination),
            };
            let destination = io::normalize_path(&destination);

            // Check if path escapes build directory
            if !destination.starts_with(build_directory) {
                debug!("License file is a symlink to a file outside of the build directory, skipping file");
                continue;
            }

            // Check if the original file was included
            if found_files.iter().any(|x| x.path() == destination) {
                debug!("License file is a symlink to another included file, skipping file");
                continue;
            }
        }

        // Create destination directory if it does not exist
        if !destination_dir.exists() {
            fs::create_dir_all(destination_dir).err_with_path("create dirs", destination_dir)?;
        }

        fs::copy(license_file.path(), destination_path).err_with_path("copy", license_file.path())?;
    }

    Ok(())
}

/// Finds license files in the given build directory.
/// Does a breadth-first search from the build directory and stops when it finds license files.
/// Only traverse to depth 2, to prevent detecting third party license files.
fn find_license_files(build_directory: &Path, source: &Source) -> Result<Vec<DirEntry>> {
    let exclude_paths: Vec<_> = source.license_exclude.iter().map(|x| build_directory.join(x)).collect();

    let mut found_files = Vec::new();

    let mut queue = VecDeque::from([(0, build_directory.to_path_buf())]);
    while let Some((depth, item)) = queue.pop_front() {
        // Read all files in the directory
        for entry in fs::read_dir(&item).err_with_path("read", &item)? {
            let entry = entry.err_with_path("iterate", &item)?;

            // Skip paths that should be excluded
            if exclude_paths.contains(&entry.path()) {
                continue;
            }

            let metadata = entry.metadata().err_with_path("read metadata of", entry.path())?;

            // If the entry is a directory, add it to the queue
            if metadata.is_dir() {
                // Only add next level if depth is below 2
                if depth < 2 {
                    queue.push_back((depth + 1, entry.path()));
                }
                continue;
            }

            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else { continue };

            // Continue searching if the file is not a license file
            if !is_license_file(file_name) {
                continue;
            }

            debug!(
                "Found license file at '{}'",
                entry.path().strip_prefix(build_directory).unwrap_or(build_directory).display()
            );
            found_files.push(entry);
        }

        // Stop searching if we found files in this directory
        if !found_files.is_empty() {
            break;
        }
    }

    Ok(found_files)
}

/// Check if the given file name matches one of the license file names and has the correct extension.
/// Returns true if the file is a license file, false otherwise
fn is_license_file(file_name: &str) -> bool {
    let file_name = &file_name.to_lowercase();

    for license_file_name in LICENSE_FILE_NAMES {
        if !file_name.starts_with(license_file_name) {
            continue;
        }

        // Skip file if it has an extension and it is not a correct extension
        if let Some(extension) = io::get_last_extension(file_name)
            && !LICENSE_FILE_EXTENSIONS.contains(&&*extension.to_lowercase())
        {
            return false;
        }

        return true;
    }

    false
}

/// Copies license files that are listed as `license_include` into the destination directory.
fn copy_include_license_files(build_directory: &Path, destination_dir: &Path, source: &Source) -> Result<()> {
    for include_path_str in &source.license_include {
        let include_path = build_directory.join(include_path_str);

        // Skip if the path does not exist
        if !include_path.exists() {
            warning!("Specified license file include path '{include_path_str}' does not exist");
            continue;
        }

        // Check if the path is a file
        let metadata = include_path.symlink_metadata().err_with_path("read metadata", &include_path)?;
        if !metadata.is_file() {
            warning!("Specified license file include path '{include_path_str}' is not a file");
            continue;
        }

        let Some(file_name) = include_path.file_name() else {
            warning!("Specified license file include path '{include_path_str}' is not a valid path");
            continue;
        };

        // Create destination directory if it does not exist
        if !destination_dir.exists() {
            fs::create_dir_all(destination_dir).err_with_path("create dirs", destination_dir)?;
        }

        fs::copy(&include_path, destination_dir.join(file_name)).err_with_path("copy", include_path)?;
    }

    Ok(())
}

// Finds the inner build directory by looking for a directory with more than just a single directory inside.
// Returns the found inner directory, or the `build_directory` if that is already the inner directory.
fn find_inner_build_dir(build_directory: PathBuf) -> Result<PathBuf> {
    let mut inner_build_directory = build_directory;
    let mut found_dir = None;

    // Keep searching until we found the absolute inner directory
    loop {
        // Read build directory to see if it contains more than just one directory
        for entry in fs::read_dir(&inner_build_directory).err_with_path("read", &inner_build_directory)? {
            let entry = entry.err_with_path("iterate", &inner_build_directory)?;
            let metadata = entry.metadata().err_with_path("read metadata of", entry.path())?;

            // Found inner directory if the directory contains files
            if !metadata.is_dir() {
                return Ok(inner_build_directory);
            }

            // Found inner directory if the directory contains more than one directory
            if found_dir.is_some() {
                return Ok(inner_build_directory);
            }

            // Set found dir to the current subdirectory
            found_dir = Some(entry.path());
        }

        // If we found only one directory, use it as new `inner_build_directory` and search this new directory
        // Otherwise stop searching, inner directory is already found
        match found_dir {
            Some(found_build_dir) => {
                inner_build_directory = found_build_dir;
                found_dir = None;
            },
            None => break,
        }
    }

    Ok(inner_build_directory)
}

#[cfg(test)]
pub mod tests {

    use std::{collections::HashMap, fs::File, str::FromStr};

    use tempfile::tempdir;

    use crate::{
        builder::builder::is_license_file,
        platforms::symlink::{create_symlink, platform},
        repositories::types::{FileSize, PathLocation},
    };

    use super::*;

    /// A helper script which creates a test source struct.
    fn create_source(license_exclude: Vec<String>, license_include: Vec<String>) -> Source {
        Source {
            url: Location::Path(PathLocation::from_str("-").unwrap()),
            mirrors: vec![],
            checksum: Checksum { sha256: [0u8; 32] },
            size: FileSize(0),
            skip_unpack: false,
            license_exclude,
            license_include,
            apply_patches_in: None,
            patches: HashMap::new(),
        }
    }

    #[test]
    fn copy_license_files_test() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path().join("foo");
        File::create(&build_dir.join("License")).unwrap();
        File::create(&build_dir.join("COPYING")).unwrap();

        // This also tests if the destination is created if it doesn't exist yet
        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, &destination, source).unwrap();
        assert!(destination.join("License").exists());
        assert!(destination.join("COPYING").exists());
    }

    #[test]
    fn copy_license_files_top_dir() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("License")).unwrap();
        fs::create_dir(&build_dir.join("foo")).unwrap();
        File::create(&build_dir.join("foo").join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("License").exists());
        assert!(!destination.join("COPYING").exists());
        assert!(!destination.join("foo").join("COPYING").exists());
    }

    #[test]
    fn copy_license_files_symlinks() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("License")).unwrap();
        platform::create_symlink(&build_dir.join("License"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("License").exists());
        assert!(!destination.join("COPYING").exists());
    }

    #[test]
    fn copy_license_files_symlinks_top_dir() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("License")).unwrap();
        fs::create_dir(&build_dir.join("foo")).unwrap();
        File::create(&build_dir.join("foo").join("COPYING")).unwrap();
        platform::create_symlink(&build_dir.join("foo").join("COPYING"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("License").exists());
        assert!(destination.join("COPYING").exists());
        assert!(!destination.join("foo").join("COPYING").exists());
    }

    #[test]
    fn copy_license_files_symlinks_escape() {
        let temp_dir = tempdir().unwrap();
        let temp_dir = temp_dir.path();
        let build_dir = temp_dir.join("build");
        let destination = tempdir().unwrap();
        let destination = destination.path();
        fs::create_dir(&build_dir).unwrap();
        File::create(&build_dir.join("License")).unwrap();
        File::create(&temp_dir.join("COPYING")).unwrap();
        platform::create_symlink(&temp_dir.join("COPYING"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(&build_dir, destination, source).unwrap();
        assert!(destination.join("License").exists());
        assert!(!destination.join("COPYING").exists());
    }

    #[test]
    fn copy_license_files_symlinks_too_deep() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        let long_path = build_dir.join("x").join("y").join("z");
        fs::create_dir_all(&long_path).unwrap();
        File::create(&long_path.join("license")).unwrap();
        platform::create_symlink(&long_path.join("license"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("license").exists());
        assert!(destination.join("COPYING").exists());
    }

    #[test]
    fn find_license_files_test() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        File::create(&build_dir.join("License")).unwrap();
        File::create(&build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        let files = find_license_files(build_dir, source).unwrap();
        let mut files: Vec<_> = files.iter().map(|x| x.path().strip_prefix(build_dir).unwrap().display().to_string()).collect();
        files.sort();

        assert_eq!(files, vec!["COPYING".to_string(), "License".to_string()]);
    }

    #[test]
    fn find_license_files_top_dir() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        File::create(&build_dir.join("License")).unwrap();
        fs::create_dir(&build_dir.join("foo")).unwrap();
        File::create(&build_dir.join("foo").join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        let files = find_license_files(build_dir, source).unwrap();
        let files: Vec<_> = files.iter().map(|x| x.path().strip_prefix(build_dir).unwrap().display().to_string()).collect();

        assert_eq!(files, vec!["License".to_string()]);
    }

    #[test]
    fn find_license_files_symlinks() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        File::create(&build_dir.join("License")).unwrap();
        platform::create_symlink(&build_dir.join("License"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        let files = find_license_files(build_dir, source).unwrap();
        let mut files: Vec<_> = files.iter().map(|x| x.path().strip_prefix(build_dir).unwrap().display().to_string()).collect();
        files.sort();

        // Note that find_license_files does not deduplicate symlinks
        assert_eq!(files, vec!["COPYING".to_string(), "License".to_string()]);
    }

    #[test]
    fn find_license_files_symlinks_top_dir() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        File::create(&build_dir.join("License")).unwrap();
        fs::create_dir(&build_dir.join("foo")).unwrap();
        File::create(&build_dir.join("foo").join("COPYING")).unwrap();
        platform::create_symlink(&build_dir.join("foo").join("COPYING"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        let files = find_license_files(build_dir, source).unwrap();
        let mut files: Vec<_> = files.iter().map(|x| x.path().strip_prefix(build_dir).unwrap().display().to_string()).collect();
        files.sort();

        assert_eq!(files, vec!["COPYING".to_string(), "License".to_string()]);
    }

    #[test]
    fn find_license_files_symlinks_too_deep() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let long_path = build_dir.join("x").join("y").join("z");
        fs::create_dir_all(&long_path).unwrap();
        File::create(&long_path.join("license")).unwrap();
        platform::create_symlink(&long_path.join("license"), &build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        let files = find_license_files(build_dir, source).unwrap();
        let files: Vec<_> = files.iter().map(|x| x.path().strip_prefix(build_dir).unwrap().display().to_string()).collect();

        assert_eq!(files, vec!["COPYING".to_string()]);
    }

    #[test]
    fn is_license_file_valid() {
        assert!(is_license_file("LICENSE"));
        assert!(is_license_file("COPYING"));
        assert!(is_license_file("COPYING.md"));
        assert!(is_license_file("COPYING-GPL3"));
        assert!(is_license_file("NOTICE"));
    }

    #[test]
    fn is_license_file_invalid() {
        assert!(!is_license_file("LICENSE.gpl"));
        assert!(!is_license_file("my-license"));
        assert!(!is_license_file("COPYING.license"));
    }

    #[test]
    fn exclude_licenses() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("License")).unwrap();
        File::create(&build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::from(["License".to_string()]), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("License").exists());
        assert!(destination.join("COPYING").exists());
    }

    #[test]
    fn exclude_all_licenses() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("License")).unwrap();
        File::create(&build_dir.join("COPYING")).unwrap();

        let source = &create_source(Vec::from(["*".to_string()]), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("License").exists());
        assert!(!destination.join("COPYING").exists());
    }

    #[test]
    fn include_exclude_license() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("foo")).unwrap();

        let source = &create_source(Vec::from(["foo".to_string()]), Vec::from(["foo".to_string()]));
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("foo").exists());
    }

    #[test]
    fn include_license_duplicates() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("foo")).unwrap();

        let source = &create_source(Vec::new(), Vec::from(["foo".to_string(), "foo".to_string()]));
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("foo").exists());
    }

    #[test]
    fn exclude_license_duplicates() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("license")).unwrap();

        let source = &create_source(Vec::from(["license".to_string(), "license".to_string()]), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("license").exists());
    }

    #[test]
    fn include_exclude_all_licenses() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("license")).unwrap();
        File::create(&build_dir.join("foo")).unwrap();

        let source = &create_source(Vec::from(["*".to_string()]), Vec::from(["foo".to_string()]));
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("license").exists());
        assert!(destination.join("foo").exists());
    }

    #[test]
    fn license_too_deep() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        let long_path = build_dir.join("x").join("y").join("z");
        fs::create_dir_all(&long_path).unwrap();
        File::create(&long_path.join("license")).unwrap();

        let source = &create_source(Vec::new(), Vec::new());
        copy_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("license").exists());
    }

    #[test]
    fn no_files_to_copy() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        let source = &create_source(Vec::new(), Vec::new());
        assert!(copy_license_files(build_dir, destination, source).is_ok());
        assert!(fs::read_dir(&destination).unwrap().next().is_none());
    }

    #[test]
    fn include_license_files() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        File::create(&build_dir.join("non-license-name")).unwrap();
        File::create(&build_dir.join("license")).unwrap();

        // Test license which is not a license name and a capitalized license file (matching with lowercase file)
        let source = &create_source(Vec::new(), Vec::from(["non-license-name".to_string(), "license".to_string()]));
        copy_include_license_files(build_dir, destination, source).unwrap();
        assert!(destination.join("non-license-name").exists());
        assert!(destination.join("license").exists());
    }

    #[test]
    fn non_existent_include_path() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        let source = &create_source(Vec::new(), Vec::from(["foo".to_string()]));
        copy_include_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("foo").exists());
    }

    #[test]
    fn non_existent_destination_path() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path().join("non-existent");
        File::create(&build_dir.join("foo")).unwrap();

        // Test if the function creates the destination directory
        let source = &create_source(Vec::new(), Vec::from(["foo".to_string()]));
        copy_include_license_files(build_dir, &destination, source).unwrap();
        assert!(destination.join("foo").exists());
    }

    #[test]
    fn incorrect_include_path_types() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let destination = tempdir().unwrap();
        let destination = destination.path();
        fs::create_dir(&build_dir.join("foo")).unwrap();
        File::create(&build_dir.join("original")).unwrap();
        create_symlink(&build_dir.join("original"), &build_dir.join("link")).unwrap();

        let source = &create_source(Vec::new(), Vec::from(["foo".to_string(), "link".to_string()]));
        copy_include_license_files(build_dir, destination, source).unwrap();
        assert!(!destination.join("foo").exists());
        assert!(!destination.join("link").exists());
    }

    #[test]
    fn find_inner_build() {
        // One file inside of the build directory
        let build_dir = tempdir().unwrap();
        let test_dir = build_dir.path().join("test.txt");
        File::create(&test_dir).unwrap();
        let inner_dir = find_inner_build_dir(build_dir.path().to_path_buf()).unwrap();
        assert_eq!(inner_dir, build_dir.path());

        // One directory with a file
        let build_dir = tempdir().unwrap();
        let test_dir = build_dir.path().join("foo");
        fs::create_dir(&test_dir).unwrap();
        let test_file = test_dir.join("test.txt");
        File::create(&test_file).unwrap();
        let inner_dir = find_inner_build_dir(build_dir.path().to_path_buf()).unwrap();
        assert_eq!(inner_dir, build_dir.path().join("foo"));
    }

    #[test]
    fn serial_empty_dirs() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let test_dir = build_dir.join("foo").join("bar");
        fs::create_dir_all(&test_dir).unwrap();
        let inner_dir = find_inner_build_dir(build_dir.to_path_buf()).unwrap();
        assert_eq!(inner_dir, test_dir);
    }

    #[test]
    fn parallel_empty_dirs() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let foo_dir = build_dir.join("foo");
        fs::create_dir(&foo_dir).unwrap();
        let bar_dir = build_dir.join("bar");
        fs::create_dir(&bar_dir).unwrap();
        let inner_dir = find_inner_build_dir(build_dir.to_path_buf()).unwrap();
        assert_eq!(inner_dir, build_dir);

        let test_file = foo_dir.join("test.txt");
        File::create(&test_file).unwrap();

        let inner_dir = find_inner_build_dir(build_dir.to_path_buf()).unwrap();
        assert_eq!(inner_dir, build_dir);
    }

    #[test]
    fn symlink_to_empty_dir() {
        let build_dir = tempdir().unwrap();
        let build_dir = build_dir.path();
        let other_dir = tempdir().unwrap();
        let other_dir = other_dir.path();

        create_symlink(other_dir, &build_dir.join("other")).unwrap();
        let inner_dir = find_inner_build_dir(build_dir.to_path_buf()).unwrap();
        assert_eq!(inner_dir, build_dir);
    }
}
