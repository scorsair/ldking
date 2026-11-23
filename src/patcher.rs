use anyhow::{Context, Result, anyhow, bail};
use goblin::elf::Elf;

use crate::elfinfo::verneed_refs;

const PT_DYNAMIC: u32 = goblin::elf::program_header::PT_DYNAMIC;
const PT_INTERP: u32 = goblin::elf::program_header::PT_INTERP;
const PT_LOAD: u32 = goblin::elf::program_header::PT_LOAD;
const SHT_GNU_VERDEF: u32 = 0x6fff_fffd;

const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_SONAME: u64 = 14;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;
const DT_STRTAB: u64 = 5;
const DT_STRSZ: u64 = 10;
const DT_AUXILIARY: u64 = 0x7fff_fffd;
const DT_FILTER: u64 = 0x7fff_ffff;
const DT_FLAGS_1: u64 = 0x6fff_fffb;
const DF_1_ORIGIN: u64 = 0x80;

const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;

/// Bounds-checked little-endian reads: malformed ELF input must produce an
/// error, never a panic.
fn le_u32(bytes: &[u8], off: usize) -> Result<u32> {
    bytes
        .get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| anyhow!("truncated ELF at offset {off:#x}"))
}

fn le_u64(bytes: &[u8], off: usize) -> Result<u64> {
    bytes
        .get(off..off + 8)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| anyhow!("truncated ELF at offset {off:#x}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunpathPatch {
    Unchanged,
    ReplacedInPlace,
    RewrittenToFreeSpace,
    AddedEntry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchResult {
    pub patch: RunpathPatch,
    /// DF_1_ORIGIN was set in DT_FLAGS_1 (makes `$ORIGIN` work in
    /// secure-execution mode, e.g. setuid transitions).
    pub origin_flag: bool,
}

impl PatchResult {
    pub fn describe(self) -> String {
        let base = match self.patch {
            RunpathPatch::Unchanged => "unchanged",
            RunpathPatch::ReplacedInPlace => "replaced in place",
            RunpathPatch::RewrittenToFreeSpace => "rewritten into free dynstr space",
            RunpathPatch::AddedEntry => "added dynamic entry",
        };
        let mut s = base.to_string();
        if self.origin_flag {
            s.push_str(" + DF_1_ORIGIN");
        }
        s
    }
}

/// Owned layout snapshot computed while goblin borrows the bytes; used to
/// mutate the buffer afterwards.
struct DynPlan {
    class: u8,
    entries: Vec<(usize, u64, u64)>, // (file offset of entry, tag, val)
    str_off: usize,
    str_sz: usize,
    /// Referenced dynstr byte ranges, merged and sorted.
    intervals: Vec<(usize, usize)>,
    first_null: Option<usize>,
    null_count: usize,
    runpath: Option<usize>, // entry index
    rpath: Option<usize>,
}

fn build_plan(bytes: &[u8]) -> Result<DynPlan> {
    let elf = Elf::parse(bytes).context("parse ELF")?;

    let class = elf.header.e_ident[goblin::elf::header::EI_CLASS];
    let data = elf.header.e_ident[goblin::elf::header::EI_DATA];
    if data != ELFDATA2LSB {
        bail!("only little-endian ELF files are supported for patching");
    }

    let dynamic = elf
        .dynamic
        .as_ref()
        .ok_or_else(|| anyhow!("no dynamic section (static binary?)"))?;

    let dyn_ph = elf
        .program_headers
        .iter()
        .find(|ph| ph.p_type == PT_DYNAMIC)
        .ok_or_else(|| anyhow!("no PT_DYNAMIC program header"))?;
    let dyn_off = dyn_ph.p_offset as usize;

    let loads: Vec<_> = elf
        .program_headers
        .iter()
        .filter(|ph| ph.p_type == PT_LOAD)
        .collect();
    let vaddr_to_off = |vaddr: u64| -> Option<usize> {
        loads
            .iter()
            .find(|ph| vaddr >= ph.p_vaddr && vaddr < ph.p_vaddr.saturating_add(ph.p_filesz))
            .map(|ph| (ph.p_offset + (vaddr - ph.p_vaddr)) as usize)
    };

    let strtab_vaddr = dynamic
        .dyns
        .iter()
        .find(|d| d.d_tag == DT_STRTAB)
        .map(|d| d.d_val)
        .ok_or_else(|| anyhow!("no DT_STRTAB"))?;
    let str_sz = dynamic
        .dyns
        .iter()
        .find(|d| d.d_tag == DT_STRSZ)
        .map(|d| d.d_val as usize)
        .ok_or_else(|| anyhow!("no DT_STRSZ"))?;
    let str_off = vaddr_to_off(strtab_vaddr)
        .ok_or_else(|| anyhow!("DT_STRTAB {strtab_vaddr:#x} is not inside a PT_LOAD segment"))?;
    str_off
        .checked_add(str_sz)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| anyhow!("dynstr range out of file bounds"))?;

    let entry_sz = if class == ELFCLASS64 { 16 } else { 8 };
    let n_entries = (dyn_ph.p_filesz as usize) / entry_sz;
    if dyn_off.saturating_add(dyn_ph.p_filesz as usize) > bytes.len() {
        bail!("PT_DYNAMIC range is outside the file bounds");
    }
    let mut entries = Vec::with_capacity(n_entries);
    let mut first_null: Option<usize> = None;
    let mut null_count = 0usize;
    let mut runpath: Option<usize> = None;
    let mut rpath: Option<usize> = None;

    for i in 0..n_entries {
        let off = dyn_off + i * entry_sz;
        let (tag, val) = if class == ELFCLASS64 {
            (le_u64(bytes, off)?, le_u64(bytes, off + 8)?)
        } else {
            (le_u32(bytes, off)? as u64, le_u32(bytes, off + 4)? as u64)
        };
        if tag == DT_NULL {
            if first_null.is_none() {
                first_null = Some(i);
            }
            null_count += 1;
        }
        match tag {
            DT_RUNPATH => runpath = Some(i),
            DT_RPATH => rpath = Some(i),
            _ => {}
        }
        entries.push((off, tag, val));
    }

    // The dynamic table is untrusted input: every R[UN]PATH offset must point
    // inside DT_STRSZ before it is used to slice the file.
    for &(_, tag, val) in &entries {
        if matches!(tag, DT_RPATH | DT_RUNPATH) && val as usize >= str_sz {
            bail!(
                "DT_RPATH/DT_RUNPATH string offset {val:#x} is outside DT_STRSZ ({str_sz} bytes); \
                 the ELF file is corrupt"
            );
        }
    }

    // Collect every referenced dynstr range: dynamic string tags, dynamic
    // symbol names, verneed/verdef file and version names.
    let mut intervals: Vec<(usize, usize)> = Vec::new();
    let mut add_ref = |val: u64| {
        if let Some(s) = elf.dynstrtab.get_at(val as usize) {
            intervals.push((val as usize, val as usize + s.len() + 1));
        }
    };
    for d in &dynamic.dyns {
        if matches!(
            d.d_tag,
            DT_NEEDED | DT_SONAME | DT_RPATH | DT_RUNPATH | DT_AUXILIARY | DT_FILTER
        ) {
            add_ref(d.d_val);
        }
    }
    for sym in elf.dynsyms.iter() {
        if sym.st_name != 0 {
            add_ref(sym.st_name as u64);
        }
    }
    let mut ver_refs_found = false;
    for r in verneed_refs(&elf, bytes) {
        ver_refs_found = true;
        add_ref(r as u64);
    }
    for r in verdef_refs(&elf, bytes) {
        ver_refs_found = true;
        add_ref(r as u64);
    }
    // Stripped objects keep DT_VERNEED/DT_VERDEF in the dynamic section but
    // lose the section headers that describe their strings. Protect the whole
    // dynstr instead of risking a version-name overwrite; the repair then
    // falls back to a default-dir symlink when a longer value is needed.
    let has_dynamic_ver = entries.iter().any(|&(_, tag, _)| {
        matches!(
            tag,
            goblin::elf::dynamic::DT_VERNEED
                | goblin::elf::dynamic::DT_VERDEF
                | goblin::elf::dynamic::DT_VERNEEDNUM
                | goblin::elf::dynamic::DT_VERDEFNUM
        )
    });
    if has_dynamic_ver && !ver_refs_found {
        intervals.push((0, str_sz));
    }
    intervals.push((0, 1)); // offset 0 is the empty string

    // Merge overlapping intervals.
    intervals.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(intervals.len());
    for (a, b) in intervals {
        match merged.last_mut() {
            Some((_, pb)) if a <= *pb => {
                if b > *pb {
                    *pb = b;
                }
            }
            _ => merged.push((a, b)),
        }
    }

    Ok(DynPlan {
        class,
        entries,
        str_off,
        str_sz,
        intervals: merged,
        first_null,
        null_count,
        runpath,
        rpath,
    })
}

fn verdef_refs(elf: &Elf, bytes: &[u8]) -> Vec<usize> {
    let mut refs = Vec::new();
    for sh in &elf.section_headers {
        if sh.sh_type != SHT_GNU_VERDEF {
            continue;
        }
        let start = sh.sh_offset as usize;
        let end = (start + sh.sh_size as usize).min(bytes.len());
        let mut pos = start;
        while pos + 20 <= end {
            let vd_cnt = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
            let vd_aux = u32::from_le_bytes([
                bytes[pos + 12],
                bytes[pos + 13],
                bytes[pos + 14],
                bytes[pos + 15],
            ]) as usize;
            let vd_next = u32::from_le_bytes([
                bytes[pos + 16],
                bytes[pos + 17],
                bytes[pos + 18],
                bytes[pos + 19],
            ]) as usize;
            let mut apos = pos + vd_aux;
            for _ in 0..vd_cnt {
                if apos + 8 > end {
                    break;
                }
                let vda_name = u32::from_le_bytes([
                    bytes[apos],
                    bytes[apos + 1],
                    bytes[apos + 2],
                    bytes[apos + 3],
                ]) as usize;
                let vda_next = u32::from_le_bytes([
                    bytes[apos + 4],
                    bytes[apos + 5],
                    bytes[apos + 6],
                    bytes[apos + 7],
                ]) as usize;
                refs.push(vda_name);
                if vda_next == 0 {
                    break;
                }
                apos += vda_next;
            }
            if vd_next == 0 {
                break;
            }
            pos += vd_next;
        }
    }
    refs
}

fn write_entry(
    bytes: &mut [u8],
    plan: &DynPlan,
    entry_file_off: usize,
    tag: u64,
    val: u64,
) -> Result<()> {
    let width = if plan.class == ELFCLASS64 { 16 } else { 8 };
    let end = entry_file_off
        .checked_add(width)
        .ok_or_else(|| anyhow!("dynamic entry offset overflow"))?;
    if end > bytes.len() {
        bail!("dynamic entry at {entry_file_off:#x} is outside the file");
    }
    if plan.class == ELFCLASS64 {
        bytes[entry_file_off..entry_file_off + 8].copy_from_slice(&tag.to_le_bytes());
        bytes[entry_file_off + 8..entry_file_off + 16].copy_from_slice(&val.to_le_bytes());
    } else {
        bytes[entry_file_off..entry_file_off + 4].copy_from_slice(&(tag as u32).to_le_bytes());
        bytes[entry_file_off + 4..entry_file_off + 8].copy_from_slice(&(val as u32).to_le_bytes());
    }
    Ok(())
}

fn write_dynstr(bytes: &mut [u8], off: usize, value: &str, cap_end: usize) -> Result<()> {
    let vb = value.as_bytes();
    let end = off
        .checked_add(vb.len())
        .ok_or_else(|| anyhow!("dynstr write offset overflow"))?;
    if end > cap_end || cap_end > bytes.len() {
        bail!(
            "dynstr write [{off:#x}..{end:#x}) exceeds its reserved range \
             (cap {cap_end:#x}, file {} bytes)",
            bytes.len()
        );
    }
    bytes[off..end].copy_from_slice(vb);
    bytes[end..cap_end].fill(0);
    Ok(())
}

/// Find a free dynstr region of `need` bytes. Byte ranges outside every
/// referenced interval are unreferenced (padding, holes or dead strings) and
/// safe to overwrite. `exclude` marks the interval of a string being moved
/// away (its old space becomes free). Returns the absolute start of the free
/// region and the absolute end the caller may write up to (writes must never
/// extend past the gap: the next referenced string follows immediately).
fn find_free_region(
    bytes: &[u8],
    plan: &DynPlan,
    need: usize,
    exclude: Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    let mut intervals: Vec<(usize, usize)> = plan
        .intervals
        .iter()
        .copied()
        .filter(|iv| Some(iv) != exclude.as_ref())
        .collect();
    intervals.sort_unstable();
    intervals.dedup();

    // walk gaps between intervals
    let mut cursor = 0usize;
    let mut gaps: Vec<(usize, usize)> = Vec::new();
    for (a, b) in &intervals {
        if *a > cursor {
            gaps.push((cursor, *a));
        }
        cursor = cursor.max(*b);
    }
    if cursor < plan.str_sz {
        gaps.push((cursor, plan.str_sz));
    }
    for (a, b) in &gaps {
        if b - a >= need {
            // non-interval bytes are dead by construction; prefer zero runs
            // so we do not clobber dead strings unnecessarily
            if bytes[plan.str_off + a..plan.str_off + b]
                .iter()
                .all(|&x| x == 0)
            {
                return Some((plan.str_off + a, plan.str_off + b));
            }
        }
    }
    // second pass: allow clobbering dead (unreferenced) strings
    for (a, b) in &gaps {
        if b - a >= need {
            return Some((plan.str_off + a, plan.str_off + b));
        }
    }
    None
}

fn set_dyn_path(bytes: &mut [u8], value: &str) -> Result<PatchResult> {
    if value.is_empty() {
        bail!("runpath value must not be empty");
    }
    let plan = build_plan(bytes)?;
    let new_len = value.len() + 1;

    // The dynamic linker ignores DT_RPATH when DT_RUNPATH is present, so
    // always edit the effective tag.
    if let Some(idx) = plan.runpath.or(plan.rpath) {
        let (entry_off, _tag, d_val) = plan.entries[idx];

        let str_end = plan
            .str_off
            .checked_add(plan.str_sz)
            .ok_or_else(|| anyhow!("dynstr range overflow"))?;
        let old_off = plan
            .str_off
            .checked_add(d_val as usize)
            .ok_or_else(|| anyhow!("R[UN]PATH string offset overflow"))?;
        if old_off >= str_end {
            bail!("R[UN]PATH string offset is outside DT_STRSZ; the ELF file is corrupt");
        }
        let nul = bytes
            .get(old_off..str_end)
            .and_then(|s| s.iter().position(|&b| b == 0))
            .ok_or_else(|| anyhow!("R[UN]PATH string is not NUL-terminated inside DT_STRSZ"))?;
        let old_len = nul + 1;
        let old_end = old_off + old_len;
        let old_str = String::from_utf8_lossy(&bytes[old_off..old_end - 1]).into_owned();
        if old_str == value {
            return finish(bytes, RunpathPatch::Unchanged, value);
        }
        if new_len <= old_len {
            write_dynstr(bytes, old_off, value, old_end)?;
            return finish(bytes, RunpathPatch::ReplacedInPlace, value);
        }
        // New value longer than the old one: look for free dynstr space.
        let iv = (d_val as usize, old_end - plan.str_off);
        if let Some((pos, cap)) = find_free_region(bytes, &plan, new_len, Some(iv)) {
            write_dynstr(bytes, pos, value, cap)?;
            write_entry(
                bytes,
                &plan,
                entry_off,
                plan.entries[idx].1,
                (pos - plan.str_off) as u64,
            )?;
            return finish(bytes, RunpathPatch::RewrittenToFreeSpace, value);
        }
        bail!(
            "new rpath ({new_len} bytes) does not fit: old string is {old_len} bytes and dynstr \
             has no free space; rebuild the binary with `-Wl,-rpath,{value}` or shorten the path"
        );
    }

    // No existing R[UN]PATH entry: add one.
    let first_null = plan
        .first_null
        .ok_or_else(|| anyhow!("no DT_NULL in dynamic section"))?;
    if plan.null_count < 2 {
        bail!(
            "cannot add DT_R[UN]PATH: dynamic section has no spare DT_NULL slot; \
             rebuild with `-Wl,-rpath,{value}`"
        );
    }
    if let Some((pos, cap)) = find_free_region(bytes, &plan, new_len, None) {
        let (entry_file_off, _, _) = plan.entries[first_null];
        write_dynstr(bytes, pos, value, cap)?;
        write_entry(
            bytes,
            &plan,
            entry_file_off,
            DT_RUNPATH,
            (pos - plan.str_off) as u64,
        )?;
        return finish(bytes, RunpathPatch::AddedEntry, value);
    }
    bail!(
        "cannot add DT_R[UN]PATH: dynstr has no free region of {} bytes; \
         rebuild with `-Wl,-rpath,{value}`",
        new_len
    )
}

/// Post-mutation hook: when the new R[UN]PATH uses `$ORIGIN`, make sure the
/// DF_1_ORIGIN flag is set in DT_FLAGS_1 so the token also expands in
/// secure-execution mode.
fn finish(bytes: &mut [u8], patch: RunpathPatch, value: &str) -> Result<PatchResult> {
    let origin_flag = if value.contains("$ORIGIN") || value.contains("${ORIGIN}") {
        ensure_origin_flag(bytes)?
    } else {
        false
    };
    Ok(PatchResult { patch, origin_flag })
}

fn ensure_origin_flag(bytes: &mut [u8]) -> Result<bool> {
    let plan = build_plan(bytes)?;
    for (off, tag, val) in &plan.entries {
        if *tag == DT_FLAGS_1 {
            if val & DF_1_ORIGIN == 0 {
                write_entry(bytes, &plan, *off, DT_FLAGS_1, val | DF_1_ORIGIN)?;
            }
            return Ok(true);
        }
    }
    // No DT_FLAGS_1 entry: add one into a spare DT_NULL slot.
    match plan.first_null {
        Some(first_null) if plan.null_count >= 2 => {
            let (off, _, _) = plan.entries[first_null];
            write_entry(bytes, &plan, off, DT_FLAGS_1, DF_1_ORIGIN)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Set DT_RUNPATH (or rewrite the DT_RPATH string) to `value` using in-place
/// file surgery only.
pub fn set_runpath(bytes: &mut [u8], value: &str) -> Result<PatchResult> {
    set_dyn_path(bytes, value)
}

/// Rewrite PT_INTERP in place (new path must not be longer than the old one).
pub fn set_interp(bytes: &mut [u8], value: &str) -> Result<()> {
    let (off, filesz) = {
        let elf = Elf::parse(bytes).context("parse ELF")?;
        if elf.header.e_ident[goblin::elf::header::EI_DATA] != ELFDATA2LSB {
            bail!("only little-endian ELF files are supported for patching");
        }
        let ph = elf
            .program_headers
            .iter()
            .find(|ph| ph.p_type == PT_INTERP)
            .ok_or_else(|| anyhow!("no PT_INTERP (not a dynamically linked executable)"))?;
        (ph.p_offset as usize, ph.p_filesz as usize)
    };
    if value.len() + 1 > filesz {
        bail!(
            "new interpreter path ({}) does not fit PT_INTERP ({} bytes)",
            value.len() + 1,
            filesz
        );
    }
    let cap_end = off
        .checked_add(filesz)
        .ok_or_else(|| anyhow!("PT_INTERP range overflow"))?;
    if cap_end > bytes.len() {
        bail!("PT_INTERP range [{off:#x}..{cap_end:#x}) is outside the file");
    }
    write_dynstr(bytes, off, value, cap_end)?;
    Ok(())
}

#[cfg(test)]
mod synthetic_tests {
    use super::*;

    fn dyn_string(elf: &Elf, tag: u64) -> Option<String> {
        let dynamic = elf.dynamic.as_ref()?;
        let val = dynamic.dyns.iter().find(|d| d.d_tag == tag)?.d_val;
        elf.dynstrtab.get_at(val as usize).map(str::to_string)
    }

    /// Assemble a minimal ELF64 dynamic object whose dynstr is laid out as
    /// `[ref][zero hole][ref]` — the hole sits *before* another referenced
    /// string, so a patcher that writes past the gap would clobber it.
    fn build_synthetic() -> Vec<u8> {
        let dynstr_off = 176usize;
        let dynstr = {
            let mut d = vec![0u8; 42];
            d[1..11].copy_from_slice(b"libc.so.6\0");
            // 11..31 stays zero (free hole)
            d[31..42].copy_from_slice(b"GLIBC_2.34\0");
            d
        };
        let dyn_off = dynstr_off + dynstr.len();
        let dyn_len = 6 * 16;
        let total = dyn_off + dyn_len;

        let mut f = vec![0u8; total];
        // Ehdr
        f[0..4].copy_from_slice(b"\x7fELF");
        f[4] = 2; // ELFCLASS64
        f[5] = 1; // ELFDATA2LSB
        f[6] = 1; // EV_CURRENT
        f[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
        f[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        f[20..24].copy_from_slice(&1u32.to_le_bytes());
        f[32..40].copy_from_slice(&(64u64).to_le_bytes()); // e_phoff
        f[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
        f[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        f[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum
        // Phdr[0]: PT_LOAD over the whole file
        let p0 = 64;
        f[p0..p0 + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        f[p0 + 8..p0 + 16].copy_from_slice(&0u64.to_le_bytes()); // offset
        f[p0 + 16..p0 + 24].copy_from_slice(&0u64.to_le_bytes()); // vaddr
        f[p0 + 32..p0 + 40].copy_from_slice(&(total as u64).to_le_bytes()); // filesz
        f[p0 + 40..p0 + 48].copy_from_slice(&(total as u64).to_le_bytes()); // memsz
        f[p0 + 48..p0 + 56].copy_from_slice(&(0x1000u64).to_le_bytes()); // align
        // Phdr[1]: PT_DYNAMIC
        let p1 = 120;
        f[p1..p1 + 4].copy_from_slice(&2u32.to_le_bytes()); // PT_DYNAMIC
        f[p1 + 8..p1 + 16].copy_from_slice(&(dyn_off as u64).to_le_bytes());
        f[p1 + 16..p1 + 24].copy_from_slice(&(dyn_off as u64).to_le_bytes());
        f[p1 + 32..p1 + 40].copy_from_slice(&(dyn_len as u64).to_le_bytes());
        f[p1 + 40..p1 + 48].copy_from_slice(&(dyn_len as u64).to_le_bytes());
        // dynstr content
        f[dynstr_off..dynstr_off + dynstr.len()].copy_from_slice(&dynstr);
        // dynamic entries
        let mut entry = |i: usize, tag: u64, val: u64| {
            let o = dyn_off + i * 16;
            f[o..o + 8].copy_from_slice(&tag.to_le_bytes());
            f[o + 8..o + 16].copy_from_slice(&val.to_le_bytes());
        };
        entry(0, DT_STRTAB, dynstr_off as u64);
        entry(1, DT_STRSZ, 42);
        entry(2, DT_NEEDED, 1); // libc.so.6
        entry(3, DT_SONAME, 31); // GLIBC_2.34 (referenced!)
        entry(4, DT_NULL, 0);
        entry(5, DT_NULL, 0); // spare slot
        f
    }

    fn dyn_get(f: &[u8], tag: u64) -> Option<u64> {
        let dyn_off = 176 + 42;
        for i in 0..6 {
            let o = dyn_off + i * 16;
            let t = u64::from_le_bytes(f[o..o + 8].try_into().unwrap());
            let v = u64::from_le_bytes(f[o + 8..o + 16].try_into().unwrap());
            if t == tag {
                return Some(v);
            }
        }
        None
    }

    #[test]
    fn runpath_wins_over_rpath_when_both_exist() {
        let mut f = build_synthetic();
        let dyn_off = 176 + 42;
        // entry 3: DT_RPATH -> "libc.so.6" (offset 1)
        let o3 = dyn_off + 3 * 16;
        f[o3..o3 + 8].copy_from_slice(&DT_RPATH.to_le_bytes());
        f[o3 + 8..o3 + 16].copy_from_slice(&1u64.to_le_bytes());
        // entry 4: DT_RUNPATH -> "GLIBC_2.34" (offset 31); entry 5 stays NULL
        let o4 = dyn_off + 4 * 16;
        f[o4..o4 + 8].copy_from_slice(&DT_RUNPATH.to_le_bytes());
        f[o4 + 8..o4 + 16].copy_from_slice(&31u64.to_le_bytes());

        set_runpath(&mut f, "/x").unwrap();
        let elf = Elf::parse(&f).unwrap();
        assert_eq!(dyn_string(&elf, DT_RUNPATH).as_deref(), Some("/x"));
        assert_eq!(dyn_string(&elf, DT_RPATH).as_deref(), Some("libc.so.6"));
    }

    #[test]
    fn stripped_version_info_protects_the_whole_dynstr() {
        let mut f = build_synthetic();
        let dyn_off = 176 + 42;
        // entry 3: existing DT_RUNPATH -> "libc.so.6" (offset 1)
        let o3 = dyn_off + 3 * 16;
        f[o3..o3 + 8].copy_from_slice(&DT_RUNPATH.to_le_bytes());
        f[o3 + 8..o3 + 16].copy_from_slice(&1u64.to_le_bytes());
        // entry 5 (spare NULL) -> DT_VERNEED, with no section headers present
        let o = dyn_off + 5 * 16;
        f[o..o + 8].copy_from_slice(&goblin::elf::dynamic::DT_VERNEED.to_le_bytes());

        // The 11-byte hole would otherwise fit, but version strings are not
        // described by section headers here, so no free region may be used.
        let err = set_runpath(&mut f, "$ORIGIN/very/long").unwrap_err();
        assert!(
            format!("{err}").contains("no free space"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn corrupt_runpath_offset_is_an_error_not_a_panic() {
        let mut f = build_synthetic();
        let dyn_off = 176 + 42;
        // Replace the DT_SONAME entry with a DT_RUNPATH entry whose string
        // offset points far outside DT_STRSZ.
        let o = dyn_off + 3 * 16;
        f[o..o + 8].copy_from_slice(&DT_RUNPATH.to_le_bytes());
        f[o + 8..o + 16].copy_from_slice(&0x00ff_fff0u64.to_le_bytes());

        let err = set_runpath(&mut f, "/x").unwrap_err();
        assert!(
            format!("{err}").contains("outside DT_STRSZ"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unterminated_runpath_string_is_an_error() {
        let mut f = build_synthetic();
        let dyn_off = 176 + 42;
        let o = dyn_off + 3 * 16;
        f[o..o + 8].copy_from_slice(&DT_RUNPATH.to_le_bytes());
        f[o + 8..o + 16].copy_from_slice(&39u64.to_le_bytes()); // "34X..." below
        f[176 + 41] = b'X'; // remove the last NUL of the dynstr

        let err = set_runpath(&mut f, "/x").unwrap_err();
        assert!(
            format!("{err}").contains("not NUL-terminated"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn added_runpath_never_clobbers_referenced_strings() {
        let mut f = build_synthetic();
        let res = set_runpath(&mut f, "$ORIGIN").unwrap();
        assert_eq!(res.patch, RunpathPatch::AddedEntry);

        let strtab = dyn_get(&f, DT_STRTAB).unwrap() as usize;
        // the new value lives in the hole
        assert_eq!(dyn_get(&f, DT_RUNPATH), Some(11));
        assert_eq!(&f[strtab + 11..strtab + 19], b"$ORIGIN\0");
        // the referenced string AFTER the hole must be intact
        assert_eq!(&f[strtab + 31..strtab + 42], b"GLIBC_2.34\0");
        // and the needed name too
        assert_eq!(&f[strtab + 1..strtab + 11], b"libc.so.6\0");
    }
}
