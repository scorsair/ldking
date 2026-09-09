use anyhow::{Context, Result, bail};
use goblin::elf::Elf;
use std::path::{Path, PathBuf};

pub const DT_NEEDED: u64 = goblin::elf::dynamic::DT_NEEDED;
pub const DT_SONAME: u64 = goblin::elf::dynamic::DT_SONAME;
pub const DT_RPATH: u64 = goblin::elf::dynamic::DT_RPATH;
pub const DT_RUNPATH: u64 = goblin::elf::dynamic::DT_RUNPATH;

pub const SHT_GNU_VERNEED: u32 = 0x6fff_fffe;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibcFlavor {
    Glibc,
    Musl,
    Uclibc,
    Static,
}

impl LibcFlavor {
    pub fn name(self) -> &'static str {
        match self {
            LibcFlavor::Glibc => "glibc",
            LibcFlavor::Musl => "musl",
            LibcFlavor::Uclibc => "uclibc",
            LibcFlavor::Static => "static",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ElfInfo {
    /// Canonical path on the host (the real file, symlinks resolved).
    pub real_path: PathBuf,
    /// Path of this file as seen inside the image/sysroot (always starts with `/`).
    pub image_path: String,
    pub machine: u16,
    pub flavor: LibcFlavor,
    pub interp: Option<String>,
    pub needed: Vec<String>,
    pub rpath: Option<String>,
    pub runpath: Option<String>,
    pub soname: Option<String>,
    /// (`file`, versions) pairs from `.gnu.version_r`, e.g. ("libc.so.6", ["GLIBC_2.34"]).
    pub verneed: Vec<(String, Vec<String>)>,
}

pub fn machine_name(machine: u16) -> &'static str {
    match machine {
        3 => "x86",
        8 => "mips",
        20 => "ppc",
        21 => "ppc64",
        22 => "ppc64le",
        40 => "arm",
        50 => "ia64",
        62 => "x86_64",
        183 => "aarch64",
        243 => "riscv64",
        _ => "unknown",
    }
}

/// Debian/RedHat multiarch triplet for an e_machine value.
pub fn multiarch(machine: u16) -> Option<&'static str> {
    match machine {
        3 => Some("i386-linux-gnu"),
        40 => Some("arm-linux-gnueabihf"),
        62 => Some("x86_64-linux-gnu"),
        183 => Some("aarch64-linux-gnu"),
        243 => Some("riscv64-linux-gnu"),
        _ => None,
    }
}

/// glibc multiarch triplet for an e_machine value.
pub fn flavor_from_interp(interp: Option<&str>) -> LibcFlavor {
    match interp {
        None => LibcFlavor::Static,
        Some(p) => {
            if p.contains("musl") {
                LibcFlavor::Musl
            } else if p.contains("uclibc") {
                LibcFlavor::Uclibc
            } else {
                LibcFlavor::Glibc
            }
        }
    }
}

/// Flavor of a shared object (no PT_INTERP): infer the libc family from its
/// verneed/needed entries; objects without a dynamic section are static.
pub fn flavor_for_shared(needed: &[String], verneed_files: &[String]) -> LibcFlavor {
    for s in needed.iter().chain(verneed_files.iter()) {
        if s.contains("musl") {
            return LibcFlavor::Musl;
        }
        if s.contains("uclibc") {
            return LibcFlavor::Uclibc;
        }
    }
    LibcFlavor::Glibc
}

/// Default library search directories the dynamic linker falls back to
/// (after cache), as image-space absolute paths.
pub fn default_dirs(machine: u16, flavor: LibcFlavor) -> Vec<String> {
    let mut dirs = Vec::new();
    match flavor {
        LibcFlavor::Glibc | LibcFlavor::Uclibc => {
            if let Some(ma) = multiarch(machine) {
                dirs.push(format!("/lib/{ma}"));
                dirs.push(format!("/usr/lib/{ma}"));
            }
            dirs.push("/lib64".into());
            dirs.push("/usr/lib64".into());
            dirs.push("/lib".into());
            dirs.push("/usr/lib".into());
        }
        LibcFlavor::Musl => {
            dirs.push("/lib".into());
            dirs.push("/usr/lib".into());
        }
        LibcFlavor::Static => {}
    }
    dirs
}

impl ElfInfo {
    /// Parse an ELF file. `real_path` is the canonical host path;
    /// `image_path` is where the file is placed inside the image.
    pub fn load(real_path: &Path, image_path: String) -> Result<ElfInfo> {
        let bytes =
            std::fs::read(real_path).with_context(|| format!("read {}", real_path.display()))?;
        let elf =
            Elf::parse(&bytes).with_context(|| format!("parse ELF {}", real_path.display()))?;

        if elf.header.e_machine == 0 {
            bail!("{}: not an ELF file (e_machine == 0)", real_path.display());
        }

        let interp = elf.interpreter.map(|s| s.to_string());

        let mut needed = Vec::new();
        let mut rpath: Option<String> = None;
        let mut runpath: Option<String> = None;
        let mut soname: Option<String> = None;

        if let Some(dynamic) = &elf.dynamic {
            for d in &dynamic.dyns {
                match d.d_tag {
                    DT_NEEDED => {
                        if let Some(s) = elf.dynstrtab.get_at(d.d_val as usize) {
                            needed.push(s.to_string());
                        }
                    }
                    DT_SONAME => soname = elf.dynstrtab.get_at(d.d_val as usize).map(String::from),
                    DT_RPATH => rpath = elf.dynstrtab.get_at(d.d_val as usize).map(String::from),
                    DT_RUNPATH => {
                        runpath = elf.dynstrtab.get_at(d.d_val as usize).map(String::from)
                    }
                    _ => {}
                }
            }
        }

        let verneed = parse_verneed(&elf, &bytes);
        let verneed_files: Vec<String> = verneed.iter().map(|(f, _)| f.clone()).collect();
        let flavor = match &interp {
            Some(p) => flavor_from_interp(Some(p)),
            None => {
                if elf.dynamic.is_none() {
                    LibcFlavor::Static
                } else {
                    flavor_for_shared(&needed, &verneed_files)
                }
            }
        };

        Ok(ElfInfo {
            real_path: real_path.to_path_buf(),
            image_path,
            machine: elf.header.e_machine,
            flavor,
            interp,
            needed,
            rpath,
            runpath,
            soname,
            verneed,
        })
    }

    pub fn machine_str(&self) -> &'static str {
        machine_name(self.machine)
    }

    /// Highest `GLIBC_x.y` version required via verneed, if any.
    pub fn glibc_max(&self) -> Option<(u32, u32)> {
        let mut best: Option<(u32, u32)> = None;
        for (_, versions) in &self.verneed {
            for v in versions {
                if let Some(rest) = v.strip_prefix("GLIBC_") {
                    let mut it = rest.split('.');
                    let major: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    let minor: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    if best.is_none_or(|(m, n)| (major, minor) > (m, n)) {
                        best = Some((major, minor));
                    }
                }
            }
        }
        best
    }

    pub fn dir(&self) -> &str {
        match self.image_path.rfind('/') {
            Some(0) => "/",
            Some(i) => &self.image_path[..i],
            None => "/",
        }
    }
}

/// Manually parse `.gnu.version_r` (the section format is identical for
/// ELF32/ELF64) and return (file, [version names]) pairs plus the string
/// table offsets referenced, so the patcher can reuse this.
pub fn parse_verneed(elf: &Elf, bytes: &[u8]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for sh in &elf.section_headers {
        if sh.sh_type != SHT_GNU_VERNEED {
            continue;
        }
        let start = sh.sh_offset as usize;
        let end = start.saturating_add(sh.sh_size as usize);
        let end = end.min(bytes.len());
        let mut pos = start;
        while pos + 16 <= end {
            let vn_version = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
            let vn_cnt = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            let vn_file = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            let vn_aux = u32::from_le_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
            ]);
            let vn_next = u32::from_le_bytes([
                bytes[pos + 12],
                bytes[pos + 13],
                bytes[pos + 14],
                bytes[pos + 15],
            ]);
            if vn_version == 0 {
                break;
            }
            let file = elf
                .dynstrtab
                .get_at(vn_file as usize)
                .unwrap_or("")
                .to_string();
            let mut versions = Vec::new();
            let mut apos = pos + vn_aux as usize;
            for _ in 0..vn_cnt {
                if apos + 16 > end {
                    break;
                }
                let vna_name = u32::from_le_bytes([
                    bytes[apos + 8],
                    bytes[apos + 9],
                    bytes[apos + 10],
                    bytes[apos + 11],
                ]);
                let vna_next = u32::from_le_bytes([
                    bytes[apos + 12],
                    bytes[apos + 13],
                    bytes[apos + 14],
                    bytes[apos + 15],
                ]);
                if let Some(name) = elf.dynstrtab.get_at(vna_name as usize) {
                    versions.push(name.to_string());
                }
                if vna_next == 0 {
                    break;
                }
                apos += vna_next as usize;
            }
            out.push((file, versions));
            if vn_next == 0 {
                break;
            }
            pos += vn_next as usize;
        }
    }
    out
}

/// String-table offsets referenced by the verneed structures.
pub fn verneed_refs(elf: &Elf, bytes: &[u8]) -> Vec<usize> {
    let mut refs = Vec::new();
    for sh in &elf.section_headers {
        if sh.sh_type != SHT_GNU_VERNEED {
            continue;
        }
        let start = sh.sh_offset as usize;
        let end = (start + sh.sh_size as usize).min(bytes.len());
        let mut pos = start;
        while pos + 16 <= end {
            let vn_cnt = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
            let vn_file = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]);
            let vn_aux = u32::from_le_bytes([
                bytes[pos + 8],
                bytes[pos + 9],
                bytes[pos + 10],
                bytes[pos + 11],
            ]);
            let vn_next = u32::from_le_bytes([
                bytes[pos + 12],
                bytes[pos + 13],
                bytes[pos + 14],
                bytes[pos + 15],
            ]);
            refs.push(vn_file as usize);
            let mut apos = pos + vn_aux as usize;
            for _ in 0..vn_cnt {
                if apos + 16 > end {
                    break;
                }
                let vna_name = u32::from_le_bytes([
                    bytes[apos + 8],
                    bytes[apos + 9],
                    bytes[apos + 10],
                    bytes[apos + 11],
                ]);
                let vna_next = u32::from_le_bytes([
                    bytes[apos + 12],
                    bytes[apos + 13],
                    bytes[apos + 14],
                    bytes[apos + 15],
                ]);
                refs.push(vna_name as usize);
                if vna_next == 0 {
                    break;
                }
                apos += vna_next as usize;
            }
            if vn_next == 0 {
                break;
            }
            pos += vn_next as usize;
        }
    }
    refs
}
