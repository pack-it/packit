# Verifier

This file explains how to use the verifier and documents the available checks.

- [Usage](#usage)
- [Checks and issues](#checks-and-issues)
- [All checks](#all-checks)
- [Implementation](#implementation)
    - [General Setup](#general-setup)
    - [Order](#order)

## Usage
To use the verifier you can use `pit check`, this will return all the issues that the verifier can find.
Important to note is the order of the issues. The most urgent issue will be listed first, meaning this issue 
needs to be solved before the other issues. The following issues **or errors** can be a result of the first issue(s). When issues are critical, errors are even to be expected.
To check issues for specific packages you can use `pit check <package-name>[@<package-version>] ...`.

To fix the issues the `pit fix` command can be used or `pit fix <package-name>[@<package-version>] ...` to fix issues for specific packages.

When packages are specified only those packages are checked when doing package related checks. Note that the initial checks and general (non-register package related checks) are still done as well. Also note that there is a chance that a package specific check will miss an issue which indirectly causes problems for the specified package (for example if the issue has to do with a dependency of the specified package). **Thats why we recommend using the more general check command (especially when doing a fix).**
<br>

## Checks and issues
The verifier has a variety of checks available. A check can have dependencies, which are checks which have to be done before it. 
Each check returns an issue which is then passed along to the repairer.

The following categories of checks exist:
- **Initial**: Checks critical features of Packit, happens before all other checks (Config.toml, permissions, etc)
- **General**: Checks Packit, but doesn't need the installed packages
- **Package**: Does checks for the installed packages

## All checks
This is a list of checks which are currently implemented in the verifier. With a type and a short explanation for each check. These checks are listed in their execution [order](#order). 

| Check Type                | Type    | Short Explanation                                                               |
| ------------------------- | ------- | ------------------------------------------------------------------------------- |
| Permissions               | Initial | Checks the permissions of the prefix directory and all its subdirectories.      |
| ConfigExistence           | Initial | Checks if the `Config.toml` exists.                                             |
| ConfigSyntax              | Initial | Checks if the `Config.toml` can be parsed.                                      |
| RegisterExistence         | Initial | Checks if the `Register.toml` exists.                                           |
| RegisterSyntax            | Initial | Checks if the `Register.toml` can be parsed.                                    |
| StrayDirectory            | General | Checks for directories which shouldn't be in the `prefix/packages` directory. This will be any directory which is empty or doesn't have the `<package-name>/<version>` structure. |
| RegisterConsistency       | Package | Checks if packages in storage also exist in the register. Note that this is package related, but cannot only check the specified packages, because packages are based on what's found in storage. |
| StorageConsistency        | Package | Checks if packages in the register also exist in the package storage in the prefix directory. |
| LocalMetadataExistence    | Package | Checks if packages have local metadata.                                         |
| ForbiddenLink             | Package | Checks packages with a forbidden link. Where a forbidden link is a package which is symlinked while it shouldn't be according to the repository metadata. |
| MissingLink               | Package | Checks if symlinks are missing for packages.                                    |
| InvalidActive             | Package | Checks if a package active version is invalid. It's invalid if: the link (destination) doesn't exist, if the package version doesn't exist or if the version specified in the register doesn't match the linked version. |
| MissingDependencies       | Package | Checks for missing dependencies in packages. A dependency is missing if one of the dependencies specified in the repository metadata is not satisfied by the dependencies from the register. |
| InvalidDependencies       | Package | Checks for invalid dependencies in packages. A dependency from the register is invalid if it doesn't satisfy any of the dependencies specified in the repository metadata. |
| MissingDependents         | Package | Checks for missing dependents of packages in the register.                      |
| InvalidDependents         | Package | Checks for invalid dependents of a package in the register. Where an invalid dependent is a package which doesn't exist or a package which doesn't have the given package as a dependency. |
| DependencyTree            | Package | Checks if the dependency tree is broken based on the dependencies specified in the register. |
| MissingDependencySymlinks | Package | Checks for missing or incorrect symlinks in the dependencies directory of a certain package. In this case incorrect means that the symlink points to the wrong destination. |
| InvalidFiles              | Package | Checks directories for invalid files (files which shouldn't be there).          |
| Alterations               | Package | Checks for alterations in packages using a checksum which is compared to the checksum from the pre-build. |
| Test                      | Package | Checks if the test from the repository metadata for a package works. Check is skipped when the `test_requirements` are not satisfied. |
| PackitGroup               | General | Checks if the packit group exists if multiuser is enabled in the `Config.toml`. |

## Implementation
In this section we will talk about the implementation and order of the verifier. This is mainly meant for contributors and is not necessary for users, but it might be interesting and provide a bit more explanation why certain things work the way they do.

### General setup
In the verifier several check types are defined, also listed in the section above. These each check a specific Packit component. Every check has a corresponding fix (at the time of writing this the only exception is the `PackitGroup` check). When the `check` command is run the verifier iterates over the checks with a certain [order](#order). It will try to find as many issues as possible and list them. It continues even when issues are found, this means that the verifier might crash at some point because of this issue. However, this is not shown as an error to the user if an issue has already been found, because this is expected behaviour in that case. Once an error has occurred we stop with the remaining checks.

The `fix` command works slightly different. When an issue is found the corresponding fix is attempted. The fix should always fix the found issue, but it doesn't have to guarantee that it fixes it in the way the user would want (although it should make a best attempt).
For example, if there are two installed packages which are not present in the register, but are in the Packit directories. The fix will try to find the active version, but if no information about this is available a default will have to be used. In such a case, a random guess is made. One of the packages will be active, it might be the wrong one. It is important to note that when deleting information permanently a prompt should always be given to the user.

To make sure that the issue is fixed, the same check is run again after the fix. If the check still fails Packit will exit and show a message describing that Packit was not able to fix this issue. To be clear, this is NOT supposed to happen, this is just an extra guardrail in case a wrong fix has been implemented.

### Order
The order of the checks is very important, each check depends on the previous checks. With every check we can assume a little bit more. We cannot assume things that we haven't checked yet. For this reason a check should NEVER depend on functionality that has not yet been checked. 

This is slightly different for a fix. Under the right circumstances a fix may try to use functionality that has not yet been checked. For fixes we try to recover information to make educated guesses about what values certain fields and files should contain. However, in certain scenarios this information might not have been checked yet. We are allowed to use this information under following conditions:
- While using this information no errors must occur, if an error occurs it must be caught.
- A (sensible) default must be available to use in case of errors.
- This is somewhat implied, but: A later check checks the used information.
