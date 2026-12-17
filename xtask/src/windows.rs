//! Windows release staging. WiX builds the MSI from the authored source.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use lt_platform::associations::windows::{RegistryValue, WindowsRegistrationPlan};
use lt_platform::associations::{AssociationKind, catalog};
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use serde::Deserialize;

use crate::{TaskError, io, linux::notices};

#[cfg(test)]
mod tests;

const TARGET: &str = "x86_64-pc-windows-msvc";
const MSI_EXECUTABLE: &str = "[#LeafturnExe]";
const REGISTRATION_EXE: &str = r"C:\Leafturn\lt-app.exe";
const NOTICES_FILE: &str = "THIRD-PARTY-NOTICES.txt";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    app_id: String,
    publisher: String,
    name: String,
    winget_id: String,
    architecture: String,
    upgrade_code: String,
    installer: String,
    portable: String,
    executable: String,
    licenses: Vec<String>,
    portable_instructions: String,
}

struct Release<'a> {
    inventory: Inventory,
    version: &'a str,
    product_code: &'a str,
}

fn valid_guid(guid: &str) -> bool {
    guid.len() == 36
        && guid.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn version_field(field: &str, limit: u16) -> bool {
    field
        .parse::<u16>()
        .is_ok_and(|value| value <= limit && value.to_string() == field)
}

impl<'a> Release<'a> {
    fn new(version: &'a str, product_code: &'a str) -> Result<Self, TaskError> {
        let inventory: Inventory =
            toml::from_str(include_str!("../../packaging/windows/release.toml"))
                .map_err(|error| TaskError::Windows(error.to_string()))?;
        let parts: Vec<_> = version.split('.').collect();
        if !matches!(parts.as_slice(), [major, minor, build]
            if version_field(major, 255) && version_field(minor, 255) && version_field(build, 65535))
        {
            return Err(TaskError::Windows(format!(
                "invalid MSI version: {version}"
            )));
        }
        if !valid_guid(product_code) || product_code.eq_ignore_ascii_case(&inventory.upgrade_code) {
            return Err(TaskError::Windows(
                "product code must be a GUID distinct from the MSI upgrade code".to_owned(),
            ));
        }
        Ok(Self {
            inventory,
            version,
            product_code,
        })
    }

    fn installer(&self) -> String {
        self.inventory.installer.replace("{version}", self.version)
    }

    fn portable(&self) -> String {
        self.inventory.portable.replace("{version}", self.version)
    }
}

fn x64_executable(bytes: &[u8]) -> bool {
    let Some(dos) = bytes.get(..64).filter(|header| header.starts_with(b"MZ")) else {
        return false;
    };
    let offset = u32::from_le_bytes(dos[60..64].try_into().unwrap()) as usize;
    let Some(pe) = bytes
        .get(offset..)
        .filter(|pe| offset >= dos.len() && pe.len() >= 26 && pe.starts_with(b"PE\0\0\x64\x86"))
    else {
        return false;
    };
    let sections = usize::from(u16::from_le_bytes([pe[6], pe[7]]));
    let optional_size = usize::from(u16::from_le_bytes([pe[20], pe[21]]));
    let flags = u16::from_le_bytes([pe[22], pe[23]]);
    if sections == 0
        || optional_size < 112
        || flags & 0x2002 != 0x0002
        || pe[24..26] != [0x0b, 0x02]
    {
        return false;
    }
    let section_start = 24 + optional_size;
    let section_end = section_start + 40 * sections;
    let Some(section_table) = pe.get(section_start..section_end) else {
        return false;
    };
    section_table.as_chunks::<40>().0.iter().all(|section| {
        let size = u64::from(u32::from_le_bytes(section[16..20].try_into().unwrap()));
        let start = u64::from(u32::from_le_bytes(section[20..24].try_into().unwrap()));
        size == 0 || (start >= (offset + section_end) as u64 && start + size <= bytes.len() as u64)
    })
}

fn installed_plan() -> std::io::Result<WindowsRegistrationPlan> {
    WindowsRegistrationPlan::for_document_types(
        REGISTRATION_EXE,
        catalog().iter().filter(|document| {
            document.kind == AssociationKind::Image || matches!(document.id, "zip" | "cbz")
        }),
    )
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

fn wix(release: &Release<'_>, plan: &WindowsRegistrationPlan) -> String {
    let inventory = &release.inventory;
    let name = xml(&inventory.name);
    let publisher = xml(&inventory.publisher);
    let upgrade_code = &inventory.upgrade_code;
    let version = release.version;
    let product_code = release.product_code;
    let executable = &inventory.executable;
    let architecture = &inventory.architecture;
    let mut source = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<Wix xmlns="http://wixtoolset.org/schemas/v4/wxs">
  <?if $(sys.BUILDARCH) != {architecture} ?>
  <?error Build this package for {architecture}. ?>
  <?endif?>
  <Package Name="{name}" Manufacturer="{publisher}" Version="{version}"
           ProductCode="{product_code}" UpgradeCode="{upgrade_code}" Scope="perUser">
    <MajorUpgrade Schedule="afterInstallInitialize" DowngradeErrorMessage="A newer version of Leafturn is already installed." />
    <MediaTemplate EmbedCab="yes" />
    <StandardDirectory Id="LocalAppDataFolder">
      <Directory Id="LeafturnDirectory" Name="{name}">
        <Component Id="LeafturnPayload" Guid="56471A69-6D67-48BD-AFE5-BC5A0C62C7F3" Bitness="always64">
          <RegistryValue Root="HKCU" Key="Software\Leafturn\Installer" Name="Installed"
                         Type="integer" Value="1" KeyPath="yes" />
          <RemoveFolder Id="RemoveLeafturnDirectory" On="uninstall" />
          <File Id="LeafturnExe" Source="payload\{executable}" />
          <Shortcut Id="LeafturnShortcut" Directory="ProgramMenuFolder" Name="{name}"
                    Target="{MSI_EXECUTABLE}" Arguments="--blank" />
"#
    );
    for file in &inventory.licenses {
        writeln!(source, r#"          <File Source="payload\{file}" />"#).unwrap();
    }
    for entry in plan.entries() {
        // Both empty REG_SZ and REG_NONE are valid OpenWithProgids markers.
        let value = match &entry.value {
            RegistryValue::String(value) => value.replace(REGISTRATION_EXE, MSI_EXECUTABLE),
            RegistryValue::None => String::new(),
        };
        let name = if entry.name.is_empty() {
            String::new()
        } else {
            format!(r#" Name="{}""#, xml(&entry.name))
        };
        writeln!(
            source,
            r#"          <RegistryValue Root="HKCU" Key="{}"{name} Type="string" Value="{}" />"#,
            xml(&entry.key),
            xml(&value)
        )
        .unwrap();
    }
    source.push_str(
        r#"        </Component>
      </Directory>
    </StandardDirectory>
    <StandardDirectory Id="ProgramMenuFolder" />
    <Feature Id="Reader">
      <ComponentRef Id="LeafturnPayload" />
    </Feature>
  </Package>
</Wix>
"#,
    );
    source
}

fn stage(
    release: &Release<'_>,
    root: &Path,
    output: &Path,
    executable: Vec<u8>,
    notices: Vec<u8>,
) -> Result<(), TaskError> {
    let inventory = &release.inventory;
    let plan = installed_plan().map_err(io(Path::new(REGISTRATION_EXE)))?;
    let mut files = vec![(inventory.executable.as_str(), executable)];
    for license in inventory
        .licenses
        .iter()
        .filter(|name| *name != NOTICES_FILE)
    {
        let path = root.join(license);
        files.push((license, fs::read(&path).map_err(io(&path))?));
    }
    files.push((NOTICES_FILE, notices));

    let payload = output.join("payload");
    fs::create_dir(output).map_err(io(output))?;
    fs::create_dir(&payload).map_err(io(&payload))?;
    for (name, bytes) in &files {
        let path = payload.join(name);
        fs::write(&path, bytes).map_err(io(&path))?;
    }
    files.push((
        &inventory.portable_instructions,
        include_bytes!("../../packaging/windows/README.txt").to_vec(),
    ));
    let archive = output.join(release.portable());
    let mut zip = ZipBuilder::new(BufWriter::new(
        File::create(&archive).map_err(io(&archive))?,
    ));
    for (name, bytes) in files {
        let mut member = MemberSpec::stored(name.as_bytes());
        member.storage = Storage::Deflated;
        zip.add(member, &bytes).map_err(io(&archive))?;
    }
    zip.finish(&[], Zip64::Auto)
        .and_then(|mut writer| writer.flush())
        .map_err(io(&archive))?;

    let installer = output.join("installer.wxs");
    fs::write(&installer, wix(release, &plan)).map_err(io(&installer))?;
    let manifest = output.join("staging.json");
    let metadata = serde_json::json!({
        "app_id": inventory.app_id,
        "name": inventory.name,
        "publisher": inventory.publisher,
        "winget_id": inventory.winget_id,
        "architecture": inventory.architecture,
        "version": release.version,
        "installer": release.installer(),
        "installer_scope": "user",
        "product_code": release.product_code,
        "upgrade_code": inventory.upgrade_code,
        "portable": release.portable()
    });
    fs::write(&manifest, format!("{metadata:#}\n")).map_err(io(&manifest))
}

pub(super) fn run(args: &[String], root: &Path, out: &mut dyn Write) -> Result<(), TaskError> {
    let [executable, output, product_code] = args else {
        return Err(TaskError::Usage(
            "expected windows-stage <lt-app.exe> <new output dir> <product GUID>".to_owned(),
        ));
    };
    let executable = Path::new(executable);
    let output = Path::new(output);
    let release = Release::new(env!("CARGO_PKG_VERSION"), product_code)?;
    let bytes = fs::read(executable).map_err(io(executable))?;
    if !x64_executable(&bytes) {
        return Err(TaskError::Windows(format!(
            "{}: expected an x64 PE executable",
            executable.display()
        )));
    }
    let metadata = notices::metadata_for(root, TARGET)
        .and_then(|metadata| notices::render(&metadata, &["lt-app"]))
        .map_err(|error| TaskError::Windows(error.to_string()))?;
    stage(&release, root, output, bytes, metadata.into_bytes())?;
    writeln!(
        out,
        "Staged installer.wxs and {} in {}",
        release.portable(),
        output.display()
    )
    .map_err(io(Path::new("<output>")))
}
