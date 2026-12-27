use std::collections::BTreeMap;
use std::io::Read as _;

use lt_provider_zip::{DEFAULT_INDEX_BUDGET, ZipIndex};
use roxmltree::{Document, Node};

use super::*;

const PRODUCT: &str = "E3F7382D-CFFE-4F32-91A1-F80B7DD680D1";
const NEXT_PRODUCT: &str = "F5C030A1-A7E5-4054-A725-E8FCE9870D5D";
const UPGRADE: &str = "4E2DC494-45BF-483C-B1D3-BAC319C6CFAB";
const PORTABLE: &str = "leafturn-1.2.3-x64-windows-portable.zip";

fn synthetic_x64_pe() -> Vec<u8> {
    let mut bytes = vec![0; 1024];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..70].copy_from_slice(b"PE\0\0\x64\x86");
    bytes[70] = 1;
    bytes[84] = 240;
    bytes[86] = 2;
    bytes[88..90].copy_from_slice(b"\x0b\x02");
    let section = 64 + 24 + 240;
    bytes[section + 16..section + 20].copy_from_slice(&512u32.to_le_bytes());
    bytes[section + 20..section + 24].copy_from_slice(&512u32.to_le_bytes());
    bytes[512..544].copy_from_slice(b"Synthetic fixture, no executable");
    bytes
}

fn element<'a, 'input>(doc: &'a Document<'input>, name: &str) -> Node<'a, 'input> {
    doc.descendants()
        .find(|node| node.has_tag_name(name))
        .unwrap()
}

fn assert_associations(doc: &Document<'_>) {
    let registry: BTreeMap<_, _> = doc
        .descendants()
        .filter(|node| node.has_tag_name("RegistryValue"))
        .map(|node| {
            assert_eq!(node.attribute("Root"), Some("HKCU"));
            let key = node.attribute("Key").unwrap();
            assert!(!key.contains("UserChoice"));
            assert!(!key.starts_with(r"Software\Classes\Directory"));
            (
                (key, node.attribute("Name").unwrap_or_default()),
                node.attribute("Value").unwrap(),
            )
        })
        .collect();
    let open_with: BTreeMap<_, _> = registry
        .iter()
        .filter_map(|(&(key, name), &value)| {
            let extension = key.strip_prefix(r"Software\Classes\.")?;
            let extension = extension.strip_suffix(r"\OpenWithProgids").unwrap();
            assert_eq!(value, "");
            Some((extension, name.strip_prefix("Leafturn.").unwrap()))
        })
        .collect();
    assert_eq!(
        open_with,
        BTreeMap::from([
            ("bmp", "Image.BMP"),
            ("cbz", "Archive.CBZ"),
            ("dds", "Image.DDS"),
            ("gif", "Image.GIF"),
            ("ico", "Image.ICO"),
            ("jpeg", "Image.JPEG"),
            ("jpg", "Image.JPEG"),
            ("png", "Image.PNG"),
            ("qoi", "Image.QOI"),
            ("tif", "Image.TIFF"),
            ("tiff", "Image.TIFF"),
            ("webp", "Image.WEBP"),
            ("zip", "Archive.ZIP"),
        ])
    );
    let expected_command = r#""[#LeafturnExe]" -- "%1""#;
    let capabilities = r"Software\Leafturn\Capabilities\FileAssociations";
    let supported = r"Software\Classes\Applications\lt-app.exe\SupportedTypes";
    for (extension, prog_id) in &open_with {
        let dotted = format!(".{extension}");
        assert_eq!(registry[&(supported, dotted.as_str())], "");
        assert_eq!(
            registry[&(capabilities, dotted.as_str())],
            format!("Leafturn.{prog_id}")
        );
        let command = format!(r"Software\Classes\Leafturn.{prog_id}\shell\open\command");
        assert_eq!(registry[&(command.as_str(), "")], expected_command);
    }
    for key in [supported, capabilities] {
        assert_eq!(
            registry
                .keys()
                .filter(|(entry_key, _)| *entry_key == key)
                .count(),
            open_with.len()
        );
    }
    assert_eq!(
        registry[&(
            r"Software\Classes\Applications\lt-app.exe\shell\open\command",
            ""
        )],
        expected_command
    );
    assert_eq!(
        registry[&(r"Software\RegisteredApplications", "Leafturn")],
        r"Software\Leafturn\Capabilities"
    );
}

fn assert_payload(doc: &Document<'_>, root: &Path, output: &Path, fixture: &[u8]) {
    let zip = fs::read(output.join(PORTABLE)).unwrap();
    let bytes = zip.as_slice();
    let index = ZipIndex::open(bytes, DEFAULT_INDEX_BUDGET).unwrap();
    let names: Vec<_> = index.iter().map(|member| member.entry.name).collect();
    assert_eq!(
        names,
        [
            b"lt-app.exe".as_slice(),
            b"NOTICE",
            b"LICENSE-APACHE",
            b"LICENSE-MIT",
            b"THIRD-PARTY-NOTICES.txt",
            b"README.txt",
        ]
    );
    let sources: Vec<_> = doc
        .descendants()
        .filter(|node| node.has_tag_name("File"))
        .map(|node| {
            node.attribute("Source")
                .unwrap()
                .strip_prefix(r"payload\")
                .unwrap()
        })
        .collect();
    assert_eq!(
        sources,
        [
            "lt-app.exe",
            "NOTICE",
            "LICENSE-APACHE",
            "LICENSE-MIT",
            "THIRD-PARTY-NOTICES.txt"
        ]
    );
    for (ordinal, name) in sources.iter().enumerate() {
        let mut member = Vec::new();
        index
            .open_member(bytes, ordinal)
            .unwrap()
            .read_to_end(&mut member)
            .unwrap();
        let staged = fs::read(output.join("payload").join(name)).unwrap();
        assert_eq!(crate::sha256(&member), crate::sha256(&staged), "{name}");
        let expected = match *name {
            "lt-app.exe" => fixture.to_vec(),
            NOTICES_FILE => b"Synthetic notices".to_vec(),
            name => fs::read(root.join(name)).unwrap(),
        };
        assert_eq!(member, expected, "{name}");
    }
    let mut readme = String::new();
    index
        .open_member(bytes, 5)
        .unwrap()
        .read_to_string(&mut readme)
        .unwrap();
    assert!(readme.contains("--portable --blank"));
    let env = lt_platform::profile::Environment {
        os: lt_platform::profile::Os::Windows,
        home: None,
        xdg_config_home: None,
        xdg_data_home: None,
        app_data: None,
        executable_directory: Some(output.to_owned()),
    };
    use lt_platform::profile::{Profile, ProfileMode};
    let portable = Profile::resolve(ProfileMode::Portable, &env).unwrap();
    assert_eq!(portable.settings_path(), output.join("settings.toml"));
    assert_eq!(portable.library_path(), output.join("library.sqlite"));
    assert_eq!(portable.thumbnail_directory(), output.join("thumbnails"));
}

#[test]
fn windows_release_metadata_matches_the_installer_and_portable_artifacts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let temporary = tempfile::tempdir().unwrap();
    let fixture = synthetic_x64_pe();
    let make = |dir, version, product| {
        let output = temporary.path().join(dir);
        let release = Release::new(version, product).unwrap();
        stage(
            &release,
            root,
            &output,
            fixture.clone(),
            b"Synthetic notices".to_vec(),
        )
        .unwrap();
        output
    };
    let output = make("first", "1.2.3", PRODUCT);
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(output.join("staging.json")).unwrap()).unwrap();
    assert_eq!(
        manifest,
        serde_json::json!({
            "app_id": "io.github.poipoi300.Leafturn",
            "name": "Leafturn",
            "publisher": "poipoi300",
            "winget_id": "poipoi300.Leafturn",
            "architecture": "x64",
            "version": "1.2.3",
            "installer": "leafturn-1.2.3-x64-windows.msi",
            "installer_scope": "user",
            "product_code": PRODUCT,
            "upgrade_code": UPGRADE,
            "portable": PORTABLE
        })
    );
    let source = fs::read_to_string(output.join("installer.wxs")).unwrap();
    let doc = Document::parse(&source).unwrap();
    let package = element(&doc, "Package");
    for (key, value) in [
        ("Name", "Leafturn"),
        ("Manufacturer", "poipoi300"),
        ("Scope", "perUser"),
        ("Version", "1.2.3"),
        ("ProductCode", PRODUCT),
        ("UpgradeCode", UPGRADE),
    ] {
        assert_eq!(package.attribute(key), Some(value));
    }
    assert!(source.contains("$(sys.BUILDARCH) != x64"));
    let component = element(&doc, "Component");
    assert_eq!(component.attribute("Bitness"), Some("always64"));
    let upgrade = element(&doc, "MajorUpgrade");
    assert_eq!(
        upgrade.attribute("Schedule"),
        Some("afterInstallInitialize")
    );
    assert!(upgrade.attribute("DowngradeErrorMessage").is_some());
    assert_eq!(upgrade.attribute("AllowSameVersionUpgrades"), None);
    let shortcut = element(&doc, "Shortcut");
    assert_eq!(shortcut.attribute("Arguments"), Some("--blank"));
    assert_eq!(shortcut.attribute("Target"), Some("[#LeafturnExe]"));
    let removal = element(&doc, "RemoveFolder");
    assert_eq!(removal.attribute("On"), Some("uninstall"));
    assert_eq!(removal.parent_element().unwrap(), component);
    assert!(!source.contains(r#"Id="AppDataFolder""#));
    assert!(!source.contains("RemoveFile"));
    assert!(!source.contains("RemoveRegistry"));
    assert_associations(&doc);
    assert_payload(&doc, root, &output, &fixture);

    let repeat = make("repeat", "1.2.3", PRODUCT);
    let digest = |path: &Path| crate::sha256(&fs::read(path.join(PORTABLE)).unwrap());
    assert_eq!(digest(&output), digest(&repeat));
    let next = make("next", "1.2.4", NEXT_PRODUCT);
    let source = fs::read_to_string(next.join("installer.wxs")).unwrap();
    let next_doc = Document::parse(&source).unwrap();
    let next_package = element(&next_doc, "Package");
    assert_eq!(next_package.attribute("Version"), Some("1.2.4"));
    assert_eq!(next_package.attribute("ProductCode"), Some(NEXT_PRODUCT));
    assert_eq!(next_package.attribute("UpgradeCode"), Some(UPGRADE));
    assert_eq!(
        element(&next_doc, "Component").attribute("Guid"),
        component.attribute("Guid")
    );
}

#[test]
fn rejects_invalid_staging_inputs() {
    for version in [
        "1.2",
        "1.2.3-preview",
        "1.2.3.4",
        "1.2.65536",
        "256.0.0",
        "1.02.3",
    ] {
        assert!(Release::new(version, PRODUCT).is_err(), "{version}");
    }
    for product in ["", "not-a-guid", UPGRADE] {
        assert!(Release::new("1.2.3", product).is_err(), "{product}");
    }
    let image = synthetic_x64_pe();
    assert!(x64_executable(&image));
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let executable = root.join("lt-app.exe");
    let output = root.join("output");
    let args = [
        "windows-stage".to_owned(),
        executable.display().to_string(),
        output.display().to_string(),
        PRODUCT.to_owned(),
    ];
    assert!(matches!(
        crate::run(&args[..1], root, &mut Vec::new()),
        Err(TaskError::Usage(_))
    ));
    let mut x86 = image.clone();
    x86[68..70].copy_from_slice(&0x014cu16.to_le_bytes());
    let mut arm64 = image.clone();
    arm64[68..70].copy_from_slice(&0xaa64u16.to_le_bytes());
    let mut dll = image.clone();
    dll[87] = 0x20;
    for malformed in [
        b"not an executable".as_slice(),
        b"MZ truncated",
        &image[..90],
        &image[..367],
        &image[..1023],
        &x86,
        &arm64,
        &dll,
    ] {
        fs::write(&executable, malformed).unwrap();
        assert!(
            crate::run(&args, root, &mut Vec::new())
                .unwrap_err()
                .to_string()
                .contains("expected an x64 PE")
        );
        assert!(!output.exists());
    }
}
