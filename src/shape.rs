//! Installer shape: the architectures, installer types and scopes a
//! manifest offers.
//!
//! An update should change versions, URLs and hashes, not what kind of
//! installers the package has. When the newly generated manifest
//! has another installer type (Inno -> NSIS, MSI -> EXE), loses or gains an
//! architecture, or switches scope (user -> machine), the update needs a
//! person to look at it: `apply` holds it for review instead of submitting.
//! The same goes for a setting of the current manifest (an upgrade behavior, a
//! portable command alias, ...) that the new manifest no longer has.

use crate::manifest::Installer;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The three sets compared between the current and the new manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    pub architectures: BTreeSet<String>,
    /// Installer type, with the nested type for archives: `zip/portable`.
    pub types: BTreeSet<String>,
    /// Scopes the manifest states; entries without a scope add nothing.
    pub scopes: BTreeSet<String>,
}

/// Types that are the same installer to a user: WiX builds MSI files and
/// AppX is the older name of MSIX.
fn same_kind(installer_type: &str) -> &str {
    match installer_type {
        "wix" => "msi",
        "appx" => "msix",
        other => other,
    }
}

pub fn shape_of(installers: &[Installer]) -> Shape {
    let mut shape = Shape::default();
    for installer in installers {
        if let Some(architecture) = &installer.architecture {
            shape.architectures.insert(architecture.clone());
        }
        if let Some(installer_type) = &installer.installer_type {
            let kind = same_kind(installer_type).to_string();
            let kind = match &installer.nested_installer_type {
                Some(nested) => format!("{kind}/{}", same_kind(nested)),
                None => kind,
            };
            shape.types.insert(kind);
        }
        if let Some(scope) = &installer.scope {
            shape.scopes.insert(scope.clone());
        }
    }
    shape
}

fn list(set: &BTreeSet<String>) -> String {
    if set.is_empty() {
        "none".to_string()
    } else {
        set.iter().cloned().collect::<Vec<_>>().join(",")
    }
}

/// What changed from `current` to `new`, one phrase per changed set. Empty
/// when the shape is the same. A set the current manifest leaves empty (no
/// scope stated, say) is not compared: the engine only adds what it detects.
pub fn changes(current: &Shape, new: &Shape) -> Vec<String> {
    let mut found = Vec::new();
    for (name, old, now) in [
        ("installer type", &current.types, &new.types),
        ("architecture", &current.architectures, &new.architectures),
        ("scope", &current.scopes, &new.scopes),
    ] {
        if !old.is_empty() && old != now {
            found.push(format!("{name} {} -> {}", list(old), list(now)));
        }
    }
    found
}

/// Keys that are expected to change or disappear with a new version.
const VOLATILE_KEYS: &[&str] = &[
    "PackageVersion",
    "InstallerUrl",
    "InstallerSha256",
    "SignatureSha256",
    "ReleaseDate",
    "ProductCode",
    "AppsAndFeaturesEntries",
    "InstallationMetadata",
    "PackageFamilyName",
    "ManifestVersion",
    "ManifestType",
];

/// The names of the settings a manifest states, wherever they are stated (at the top or in an
/// installer entry): `UpgradeBehavior`, `NestedInstallerFiles.PortableCommandAlias`, ... Keys
/// that change with every version are left out.
pub fn field_names(text: &str) -> Result<BTreeSet<String>, String> {
    let value: serde_yaml::Value = serde_yaml::from_str(text).map_err(|error| error.to_string())?;
    let mut names = BTreeSet::new();
    collect_names(&value, &mut names);
    Ok(names)
}

fn collect_names(value: &serde_yaml::Value, names: &mut BTreeSet<String>) {
    let Some(map) = value.as_mapping() else {
        return;
    };
    for (key, inner) in map {
        let Some(key) = key.as_str() else {
            continue;
        };
        if key == "Installers" {
            for entry in inner.as_sequence().into_iter().flatten() {
                collect_names(entry, names);
            }
            continue;
        }
        if VOLATILE_KEYS.contains(&key) {
            continue;
        }
        names.insert(key.to_string());
        let nested: Vec<&serde_yaml::Value> = match inner {
            serde_yaml::Value::Mapping(_) => vec![inner],
            serde_yaml::Value::Sequence(items) => items.iter().collect(),
            _ => Vec::new(),
        };
        for item in nested {
            for sub in item
                .as_mapping()
                .into_iter()
                .flatten()
                .filter_map(|(k, _)| k.as_str())
            {
                names.insert(format!("{key}.{sub}"));
            }
        }
    }
}

/// Settings the current manifest has and the new one lacks.
pub fn lost_fields(current: &str, new: &str) -> Vec<String> {
    let (Ok(old), Ok(now)) = (field_names(current), field_names(new)) else {
        return Vec::new();
    };
    old.difference(&now).cloned().collect()
}

/// The newest version folder of a package in a winget-pkgs clone, and its
/// installer manifest. Versions are compared the way WinGet orders them.
pub fn newest_installer_manifest(repo_root: &Path, package_id: &str) -> Option<PathBuf> {
    let first = package_id.chars().next()?.to_ascii_lowercase();
    let mut folder = repo_root.join("manifests").join(first.to_string());
    for part in package_id.split('.') {
        folder.push(part);
    }
    let file_name = format!("{package_id}.installer.yaml");
    let mut best: Option<(String, PathBuf)> = None;
    for entry in std::fs::read_dir(&folder).ok()?.flatten() {
        let path = entry.path().join(&file_name);
        if !path.is_file() {
            // Not a version folder: a sub-package such as Foo.Bar.Beta.
            continue;
        }
        let version = entry.file_name().to_string_lossy().to_string();
        let newer = best.as_ref().is_none_or(|(current, _)| {
            crate::version::compare_versions(&version, current) == std::cmp::Ordering::Greater
        });
        if newer {
            best = Some((version, path));
        }
    }
    best.map(|(_, path)| path)
}

/// The generated installer manifest somewhere below `dir`.
pub fn find_installer_manifest(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let file_type = entry.file_type().ok()?;
        let path = entry.path();
        if file_type.is_dir() {
            if let Some(found) = find_installer_manifest(&path) {
                return Some(found);
            }
        } else if file_type.is_file()
            && path
                .file_name()
                .map(|name| {
                    name.to_string_lossy()
                        .to_ascii_lowercase()
                        .ends_with(".installer.yaml")
                })
                .unwrap_or(false)
        {
            return Some(path);
        }
    }
    None
}

/// Compare the generated manifest with the current one. `Ok(None)`:
/// same shape; `Ok(Some(why))`: hold for review; `Err`: could not compare.
pub fn check(current_manifest: &Path, generated_manifest: &Path) -> Result<Option<String>, String> {
    let read = |path: &Path| -> Result<Vec<Installer>, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        crate::manifest::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
    };
    let current = shape_of(&read(current_manifest)?);
    let new = shape_of(&read(generated_manifest)?);
    let mut found = changes(&current, &new);
    if let (Ok(old_text), Ok(new_text)) = (
        std::fs::read_to_string(current_manifest),
        std::fs::read_to_string(generated_manifest),
    ) {
        let lost = lost_fields(&old_text, &new_text);
        if !lost.is_empty() {
            found.push(format!(
                "settings of the current manifest are missing: {}",
                lost.join(", ")
            ));
        }
    }
    Ok((!found.is_empty()).then(|| format!("review: {}", found.join("; "))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installer(arch: &str, kind: &str, nested: Option<&str>, scope: Option<&str>) -> Installer {
        Installer {
            url: format!("https://e.com/{arch}"),
            sha256: String::new(),
            architecture: Some(arch.into()),
            installer_type: Some(kind.into()),
            nested_installer_type: nested.map(str::to_string),
            scope: scope.map(str::to_string),
        }
    }

    #[test]
    fn same_shape_has_no_changes() {
        let old = shape_of(&[installer("x64", "wix", None, Some("machine"))]);
        let new = shape_of(&[installer("x64", "msi", None, Some("machine"))]);
        assert!(changes(&old, &new).is_empty());
    }

    #[test]
    fn type_architecture_and_scope_changes_are_named() {
        let old = shape_of(&[
            installer("x64", "inno", None, Some("user")),
            installer("x86", "inno", None, Some("user")),
        ]);
        let new = shape_of(&[installer("x64", "nullsoft", None, Some("machine"))]);
        assert_eq!(
            changes(&old, &new),
            vec![
                "installer type inno -> nullsoft".to_string(),
                "architecture x64,x86 -> x64".to_string(),
                "scope user -> machine".to_string(),
            ]
        );
    }

    #[test]
    fn nested_type_counts_and_unstated_scope_is_not_compared() {
        let old = shape_of(&[installer("x64", "zip", Some("portable"), None)]);
        let new = shape_of(&[installer("x64", "zip", Some("exe"), Some("user"))]);
        assert_eq!(
            changes(&old, &new),
            vec!["installer type zip/portable -> zip/exe".to_string()]
        );
    }

    const OLD: &str = "PackageIdentifier: A.B
PackageVersion: 1.0.0
InstallerType: zip
Installers:
- Architecture: x64
  NestedInstallerType: portable
  NestedInstallerFiles:
  - RelativeFilePath: a.exe
    PortableCommandAlias: a
  UpgradeBehavior: uninstallPrevious
  InstallerUrl: https://e.com/1
  InstallerSha256: AA
ManifestType: installer
";

    #[test]
    fn dropped_settings_are_named() {
        let new = "PackageIdentifier: A.B
PackageVersion: 2.0.0
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: a.exe
Installers:
- Architecture: x64
  InstallerUrl: https://e.com/2
  InstallerSha256: BB
ManifestType: installer
";
        assert_eq!(
            lost_fields(OLD, new),
            vec![
                "NestedInstallerFiles.PortableCommandAlias".to_string(),
                "UpgradeBehavior".to_string()
            ]
        );
    }

    #[test]
    fn settings_moved_to_the_top_level_or_changed_are_not_lost() {
        let new = "PackageIdentifier: A.B
PackageVersion: 2.0.0
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: b.exe
  PortableCommandAlias: a
UpgradeBehavior: install
ReleaseDate: 2026-01-01
Installers:
- Architecture: x64
  InstallerUrl: https://e.com/2
  InstallerSha256: BB
ManifestType: installer
";
        assert!(lost_fields(OLD, new).is_empty());
    }

    #[test]
    fn unreadable_manifests_report_nothing() {
        assert!(lost_fields("a: [", OLD).is_empty());
    }

    #[test]
    fn finds_newest_version_folder() {
        let root = std::env::temp_dir().join(format!("pkgscout-shape-{}", std::process::id()));
        let base = root.join("manifests/f/Foo/Bar");
        for version in ["1.9.0", "1.10.0"] {
            std::fs::create_dir_all(base.join(version)).unwrap();
            std::fs::write(base.join(version).join("Foo.Bar.installer.yaml"), "x").unwrap();
        }
        std::fs::create_dir_all(base.join("Beta/2.0")).unwrap();
        let found = newest_installer_manifest(&root, "Foo.Bar").unwrap();
        assert!(
            found.ends_with("1.10.0/Foo.Bar.installer.yaml"),
            "{}",
            found.display()
        );
        assert_eq!(
            find_installer_manifest(&base).map(|p| p.is_file()),
            Some(true)
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
