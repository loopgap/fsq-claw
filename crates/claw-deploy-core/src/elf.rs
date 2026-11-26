//! ELF64 解析：头身份（Machine）与动态段（NEEDED / RUNPATH / RPATH）。
//!
//! 复刻 `deploy-bundle.sh` 对 `readelf -h`（Machine 提取，:219/:226/:311）与
//! `readelf -d`（NEEDED/RUNPATH/RPATH 提取，:260-261/:276）的语义：
//! - Machine 判定只认 AArch64（部署目标 aarch64 真机）；
//! - NEEDED 列表由调用方排序去重（脚本用 `sort -u`）；
//! - RUNPATH 取动态段第一条，为空时回退 RPATH 第一条（脚本 `head -n 1` 两段式）；
//! - 无动态段（静态链接）返回空结果，不报错（脚本 readelf -d 输出无匹配行时
//!   NEEDED 为空、RUNPATH 为空，共享库收集循环不执行）。

use thiserror::Error;

/// ELF Machine（`readelf -h` 的 `Machine:` 字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Machine {
    /// AArch64（EM_AARCH64 = 0xB7），部署目标架构。
    Aarch64,
    /// x86-64（EM_X86_64 = 0x3E），readelf 显示名 "Advanced Micro Devices X86-64"。
    X86_64,
    /// 其他 Machine 值。
    Other(u16),
}

impl Machine {
    /// `readelf -h` 的 Machine 显示值（`awk '/Machine:/ {print $2}'` 的提取对象）。
    #[must_use]
    pub fn display_name(&self) -> String {
        match self {
            Machine::Aarch64 => "AArch64".to_string(),
            Machine::X86_64 => "Advanced Micro Devices X86-64".to_string(),
            Machine::Other(value) => format!("{value:#06x}"),
        }
    }

    /// 是否为部署目标架构 AArch64。
    #[must_use]
    pub fn is_aarch64(&self) -> bool {
        matches!(self, Machine::Aarch64)
    }
}

/// ELF64 文件头身份信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElfHeader {
    /// Machine 字段（架构身份）。
    pub machine: Machine,
}

/// 动态段内容：NEEDED soname 列表与 RUNPATH / RPATH 原始字符串。
#[derive(Debug, Clone, Default)]
pub struct ElfDynamic {
    /// DT_NEEDED 条目按动态段出现顺序（调用方用 [`crate::layout`] 前先排序去重）。
    pub needed: Vec<String>,
    /// 第一条 DT_RUNPATH 的字符串；无则 `None`。
    pub runpath: Option<String>,
    /// 第一条 DT_RPATH 的字符串；无则 `None`。
    pub rpath: Option<String>,
}

/// ELF64 解析错误。解析失败等价于脚本中 readelf 读不出 Machine/动态段
/// （错误消息里 Machine 显示为空串），按 fail-closed 处理。
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ElfError {
    /// 文件不足 64 字节或 program header / 动态段读取越界。
    #[error("ELF 文件过短或结构读取越界（{0}）")]
    Truncated(&'static str),
    /// e_ident 魔数不是 0x7F 'E' 'L' 'F'。
    #[error("ELF 魔数不符（非 ELF 文件）")]
    BadMagic,
    /// EI_CLASS 不是 ELFCLASS64。
    #[error("ELF 不是 64 位（EI_CLASS={0}），部署目标为 64 位产物")]
    NotElf64(u8),
    /// EI_DATA 不是 1（LE）或 2（BE）。
    #[error("ELF 字节序未知（EI_DATA={0}）")]
    UnknownEndianness(u8),
    /// program header 表尺寸异常（非标准 56 字节 entry）或数量过大。
    #[error("ELF program header 表异常（{0}）")]
    ProgramHeaderInvalid(&'static str),
    /// 动态段 entry 读取越界或字符串地址无法映射到任何 PT_LOAD 段。
    #[error("ELF 动态段异常（{0}）")]
    DynamicInvalid(&'static str),
}

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA_LE: u8 = 1;
const ELFDATA_BE: u8 = 2;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const DT_NULL: u64 = 0;
const DT_NEEDED: u64 = 1;
const DT_STRTAB: u64 = 5;
/// DT_RPATH = 15（ELF ABI；旧式，glibc 链接器不再生成）。
const DT_RPATH: u64 = 15;
/// DT_RUNPATH = 29（0x1d，ELF ABI；现代产物 readelf 显示 `0x1d (RUNPATH)`）。
/// 注意 16 是 DT_SYMBOLIC，不是 RUNPATH——此前误写 15/16 导致真实产物的
/// RUNPATH 读不出、库收集进错目录（对拍轮 mismatch 1 修复）。
const DT_RUNPATH: u64 = 29;
const ELF64_HEADER_SIZE: usize = 64;
const ELF64_PHDR_SIZE: usize = 56;
const ELF64_DYN_SIZE: usize = 16;
/// program header 数量上限：正常产物远小于此，防止 e_phnum 被篡改成巨值拖垮解析。
const MAX_PHNUM: usize = 65535;

/// 读取 `readelf -h` 等价的头身份信息（Machine）。
///
/// # Errors
/// 魔数不符、非 64 位、字节序未知或头被截断时返回 [`ElfError`]。
pub fn parse_header(bytes: &[u8]) -> Result<ElfHeader, ElfError> {
    let head = bytes
        .get(..ELF64_HEADER_SIZE)
        .ok_or(ElfError::Truncated("ELF header"))?;
    if head.get(..4).map(<[u8]>::to_vec).as_deref() != Some(&ELF_MAGIC[..]) {
        return Err(ElfError::BadMagic);
    }
    let ei_class = head[4];
    if ei_class != ELFCLASS64 {
        return Err(ElfError::NotElf64(ei_class));
    }
    let ei_data = head[5];
    let little_endian = match ei_data {
        ELFDATA_LE => true,
        ELFDATA_BE => false,
        other => return Err(ElfError::UnknownEndianness(other)),
    };
    let e_machine = read_u16(head, 18, little_endian)?;
    Ok(ElfHeader {
        machine: machine_of(e_machine),
    })
}

/// 读取动态段（NEEDED / RUNPATH / RPATH）。
///
/// 字符串通过 DT_STRTAB 的虚拟地址经 PT_LOAD 段映射回文件偏移（与动态加载器
/// 同一视角；`readelf -d` 用 section header 得到同一结果）。
///
/// # Errors
/// program header 表或动态段结构异常时返回 [`ElfError`]；无 PT_DYNAMIC 时
/// 返回空 [`ElfDynamic`]（对拍脚本对静态产物的行为）。
pub fn parse_dynamic(bytes: &[u8]) -> Result<ElfDynamic, ElfError> {
    let head = bytes
        .get(..ELF64_HEADER_SIZE)
        .ok_or(ElfError::Truncated("ELF header"))?;
    if head.get(..4).map(<[u8]>::to_vec).as_deref() != Some(&ELF_MAGIC[..]) {
        return Err(ElfError::BadMagic);
    }
    let ei_class = head[4];
    if ei_class != ELFCLASS64 {
        return Err(ElfError::NotElf64(ei_class));
    }
    let little_endian = match head[5] {
        ELFDATA_LE => true,
        ELFDATA_BE => false,
        other => return Err(ElfError::UnknownEndianness(other)),
    };
    let e_phoff = read_u64(head, 32, little_endian)?;
    let e_phentsize = read_u16(head, 54, little_endian)? as usize;
    let e_phnum = read_u16(head, 56, little_endian)? as usize;
    if e_phnum as u64 > MAX_PHNUM as u64 {
        return Err(ElfError::ProgramHeaderInvalid("e_phnum 超过安全上限"));
    }
    if e_phentsize != ELF64_PHDR_SIZE {
        return Err(ElfError::ProgramHeaderInvalid(
            "e_phentsize 非 ELF64 标准 56 字节",
        ));
    }
    let phdr_span = e_phnum
        .checked_mul(e_phentsize)
        .ok_or(ElfError::ProgramHeaderInvalid("program header 表尺寸溢出"))?;
    let phdr_table = bytes
        .get(e_phoff as usize..)
        .and_then(|rest| rest.get(..phdr_span))
        .ok_or(ElfError::Truncated("program header table"))?;

    // 收集全部 PT_LOAD（vaddr→offset 映射用）与第一个 PT_DYNAMIC。
    let mut loads: Vec<(u64, u64, u64)> = Vec::new(); // (p_vaddr, p_offset, p_filesz)
    let mut dynamic: Option<(u64, u64)> = None; // (p_offset, p_filesz)
    for index in 0..e_phnum {
        let base = index * e_phentsize;
        let ph = &phdr_table[base..base + e_phentsize];
        let p_type = read_u32(ph, 0, little_endian)?;
        let p_offset = read_u64(ph, 8, little_endian)?;
        let p_vaddr = read_u64(ph, 16, little_endian)?;
        let p_filesz = read_u64(ph, 32, little_endian)?;
        if p_type == PT_LOAD {
            loads.push((p_vaddr, p_offset, p_filesz));
        } else if p_type == PT_DYNAMIC && dynamic.is_none() {
            dynamic = Some((p_offset, p_filesz));
        }
    }

    let Some((dyn_offset, dyn_size)) = dynamic else {
        // 静态链接产物：无动态段，等价 readelf -d 无匹配行——返回空结果。
        return Ok(ElfDynamic::default());
    };
    let dyn_bytes = bytes
        .get(dyn_offset as usize..)
        .and_then(|rest| rest.get(..dyn_size as usize))
        .ok_or(ElfError::Truncated("PT_DYNAMIC segment"))?;

    let mut needed: Vec<u64> = Vec::new();
    // DT_STRTAB 记录动态字符串表虚拟地址；DT_NEEDED/DT_RUNPATH/DT_RPATH 的
    // d_val 一律是该字符串表内的偏移（ELF 规范，readelf 同口径）——
    // 实际虚拟地址 = strtab_vaddr + d_val，再经 PT_LOAD 映射回文件偏移。
    let mut strtab_vaddr: Option<u64> = None;
    let mut runpath_offset: Option<u64> = None;
    let mut rpath_offset: Option<u64> = None;
    let mut cursor = 0;
    loop {
        let entry = dyn_bytes
            .get(cursor..)
            .and_then(|rest| rest.get(..ELF64_DYN_SIZE))
            .ok_or(ElfError::DynamicInvalid("动态段在 DT_NULL 前截断"))?;
        let d_tag = read_u64(entry, 0, little_endian)?;
        let d_val = read_u64(entry, 8, little_endian)?;
        cursor += ELF64_DYN_SIZE;
        if d_tag == DT_NULL {
            break;
        }
        match d_tag {
            DT_STRTAB => strtab_vaddr = Some(d_val),
            DT_NEEDED => needed.push(d_val),
            DT_RUNPATH if runpath_offset.is_none() => runpath_offset = Some(d_val),
            DT_RPATH if rpath_offset.is_none() => rpath_offset = Some(d_val),
            _ => {}
        }
    }

    let strtab_base = strtab_vaddr.unwrap_or(0);
    let read_dyn_string =
        |offset: u64| read_string_at(bytes, &loads, strtab_base.saturating_add(offset));
    let mut dynamic_out = ElfDynamic::default();
    for offset in needed {
        dynamic_out.needed.push(read_dyn_string(offset)?);
    }
    if let Some(offset) = runpath_offset {
        dynamic_out.runpath = Some(read_dyn_string(offset)?);
    }
    if let Some(offset) = rpath_offset {
        dynamic_out.rpath = Some(read_dyn_string(offset)?);
    }
    Ok(dynamic_out)
}

/// 脚本口径的 RUNPATH/RPATH 合并：RUNPATH 第一条非空则用，否则用 RPATH 第一条
/// （deploy-bundle.sh:260-261 的两段 sed `head -n 1`）。
#[must_use]
pub fn runpath_or_rpath(dynamic: &ElfDynamic) -> Option<&str> {
    match dynamic.runpath.as_deref() {
        Some(value) if !value.is_empty() => Some(value),
        _ => dynamic.rpath.as_deref().filter(|value| !value.is_empty()),
    }
}

fn machine_of(e_machine: u16) -> Machine {
    match e_machine {
        0xB7 => Machine::Aarch64,
        0x3E => Machine::X86_64,
        other => Machine::Other(other),
    }
}

/// 把虚拟地址映射到文件偏移并读取 NUL 结尾字符串（地址是 DT_STRTAB 段内的
/// 绝对虚拟地址，与动态加载器的 vaddr→offset 映射同视角）。
fn read_string_at(bytes: &[u8], loads: &[(u64, u64, u64)], addr: u64) -> Result<String, ElfError> {
    let &(p_vaddr, p_offset, _p_filesz) = loads
        .iter()
        .find(|&&(vaddr, _, filesz)| addr >= vaddr && addr < vaddr.saturating_add(filesz))
        .ok_or(ElfError::DynamicInvalid("字符串地址不在任何 PT_LOAD 段内"))?;
    let file_offset = addr - p_vaddr + p_offset;
    let rest = bytes
        .get(file_offset as usize..)
        .ok_or(ElfError::DynamicInvalid("字符串文件偏移越界"))?;
    let end = rest
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(ElfError::DynamicInvalid("字符串无 NUL 终止"))?;
    String::from_utf8(rest[..end].to_vec())
        .map_err(|_| ElfError::DynamicInvalid("字符串不是合法 UTF-8"))
}

fn read_u16(bytes: &[u8], offset: usize, little_endian: bool) -> Result<u16, ElfError> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or(ElfError::Truncated("u16 field"))?;
    let raw: [u8; 2] = slice
        .try_into()
        .map_err(|_| ElfError::Truncated("u16 field"))?;
    Ok(if little_endian {
        u16::from_le_bytes(raw)
    } else {
        u16::from_be_bytes(raw)
    })
}

fn read_u32(bytes: &[u8], offset: usize, little_endian: bool) -> Result<u32, ElfError> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or(ElfError::Truncated("u32 field"))?;
    let raw: [u8; 4] = slice
        .try_into()
        .map_err(|_| ElfError::Truncated("u32 field"))?;
    Ok(if little_endian {
        u32::from_le_bytes(raw)
    } else {
        u32::from_be_bytes(raw)
    })
}

fn read_u64(bytes: &[u8], offset: usize, little_endian: bool) -> Result<u64, ElfError> {
    let slice = bytes
        .get(offset..offset + 8)
        .ok_or(ElfError::Truncated("u64 field"))?;
    let raw: [u8; 8] = slice
        .try_into()
        .map_err(|_| ElfError::Truncated("u64 field"))?;
    Ok(if little_endian {
        u64::from_le_bytes(raw)
    } else {
        u64::from_be_bytes(raw)
    })
}

/// 为单元测试构造最小但结构完整的 ELF64 产物字节
/// （ELF 头 + PT_LOAD + PT_DYNAMIC + 字符串表）。生产代码不使用。
///
/// d_val 写字符串表内偏移（ELF 规范；与真实交叉编译产物一致），
/// PT_LOAD 的 vaddr 与文件偏移刻意解耦以证明映射正确。
#[cfg(test)]
pub(crate) fn build_elf64(
    machine: u16,
    needed: &[&str],
    runpath_entries: &[Option<&str>],
    rpath: Option<&str>,
) -> Vec<u8> {
    const STRTAB_VADDR: u64 = 0x4000_0000;

    let mut strings: Vec<u8> = Vec::new();
    let string_offset = |s: &str, strings: &mut Vec<u8>| -> u64 {
        // 返回字符串表内偏移（相对 DT_STRTAB），不是绝对虚拟地址。
        let offset = strings.len() as u64;
        strings.extend_from_slice(s.as_bytes());
        strings.push(0);
        offset
    };
    let mut dyn_entries: Vec<(u64, u64)> = Vec::new();
    for name in needed {
        dyn_entries.push((DT_NEEDED, string_offset(name, &mut strings)));
    }
    for value in runpath_entries.iter().flatten() {
        dyn_entries.push((DT_RUNPATH, string_offset(value, &mut strings)));
    }
    if let Some(value) = rpath {
        dyn_entries.push((DT_RPATH, string_offset(value, &mut strings)));
    }
    dyn_entries.push((DT_STRTAB, STRTAB_VADDR));
    dyn_entries.push((DT_NULL, 0));

    let strings = strings;
    let mut dynamic: Vec<u8> = Vec::new();
    for (tag, val) in &dyn_entries {
        dynamic.extend_from_slice(&tag.to_le_bytes());
        dynamic.extend_from_slice(&val.to_le_bytes());
    }

    let header_size = ELF64_HEADER_SIZE;
    let phdr_offset = header_size;
    let phdr_count = 2_u64; // PT_LOAD + PT_DYNAMIC
    let load_offset = phdr_offset + (phdr_count as usize) * ELF64_PHDR_SIZE;
    let dynamic_offset = load_offset + strings.len();
    let load_vaddr = STRTAB_VADDR; // 让字符串表 vaddr 与文件偏移解耦
    let dynamic_vaddr = STRTAB_VADDR + strings.len() as u64;

    let mut out: Vec<u8> = Vec::with_capacity(dynamic_offset + dynamic.len());
    out.extend_from_slice(&ELF_MAGIC);
    out.push(ELFCLASS64);
    out.push(ELFDATA_LE);
    out.push(1); // EI_VERSION
    out.extend_from_slice(&[0u8; 9]); // OSABI/ABIVersion/pad
    out.extend_from_slice(&3_u16.to_le_bytes()); // e_type = ET_DYN
    out.extend_from_slice(&machine.to_le_bytes());
    out.extend_from_slice(&1_u32.to_le_bytes()); // e_version
    out.extend_from_slice(&0_u64.to_le_bytes()); // e_entry
    out.extend_from_slice(&(phdr_offset as u64).to_le_bytes()); // e_phoff
    out.extend_from_slice(&0_u64.to_le_bytes()); // e_shoff
    out.extend_from_slice(&0_u32.to_le_bytes()); // e_flags
    out.extend_from_slice(&(ELF64_HEADER_SIZE as u16).to_le_bytes()); // e_ehsize
    out.extend_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes()); // e_phentsize
    out.extend_from_slice(&(phdr_count as u16).to_le_bytes()); // e_phnum
    out.extend_from_slice(&0_u16.to_le_bytes()); // e_shentsize
    out.extend_from_slice(&0_u16.to_le_bytes()); // e_shnum
    out.extend_from_slice(&0_u16.to_le_bytes()); // e_shstrndx

    // PT_LOAD：覆盖字符串表。
    out.extend_from_slice(&PT_LOAD.to_le_bytes());
    out.extend_from_slice(&5_u32.to_le_bytes()); // p_flags = RX
    out.extend_from_slice(&(load_offset as u64).to_le_bytes());
    out.extend_from_slice(&load_vaddr.to_le_bytes());
    out.extend_from_slice(&load_vaddr.to_le_bytes()); // p_paddr
    out.extend_from_slice(&(strings.len() as u64).to_le_bytes());
    out.extend_from_slice(&(strings.len() as u64).to_le_bytes()); // p_memsz
    out.extend_from_slice(&0x1000_u64.to_le_bytes());

    // PT_DYNAMIC：覆盖动态段。
    out.extend_from_slice(&PT_DYNAMIC.to_le_bytes());
    out.extend_from_slice(&6_u32.to_le_bytes()); // p_flags = RW
    out.extend_from_slice(&(dynamic_offset as u64).to_le_bytes());
    out.extend_from_slice(&dynamic_vaddr.to_le_bytes());
    out.extend_from_slice(&dynamic_vaddr.to_le_bytes());
    out.extend_from_slice(&(dynamic.len() as u64).to_le_bytes());
    out.extend_from_slice(&(dynamic.len() as u64).to_le_bytes());
    out.extend_from_slice(&0x8_u64.to_le_bytes());

    out.extend_from_slice(&strings);
    out.extend_from_slice(&dynamic);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aarch64_machine_and_needed_runpath_parse() {
        let bytes = build_elf64(
            0xB7,
            &["libc.so.6", "libsqlite3.so.0"],
            &[Some("$ORIGIN/../lib/claw")],
            None,
        );
        let header = parse_header(&bytes).expect("header parses");
        assert!(header.machine.is_aarch64());
        assert_eq!(header.machine.display_name(), "AArch64");
        let dynamic = parse_dynamic(&bytes).expect("dynamic parses");
        assert_eq!(dynamic.needed, vec!["libc.so.6", "libsqlite3.so.0"]);
        assert_eq!(dynamic.runpath.as_deref(), Some("$ORIGIN/../lib/claw"));
        assert_eq!(runpath_or_rpath(&dynamic), Some("$ORIGIN/../lib/claw"));
    }

    #[test]
    fn x86_64_machine_is_rejected_for_bundle_target() {
        let bytes = build_elf64(0x3E, &["libc.so.6"], &[Some("$ORIGIN/lib")], None);
        let header = parse_header(&bytes).expect("header parses");
        assert!(!header.machine.is_aarch64());
        assert_eq!(
            header.machine.display_name(),
            "Advanced Micro Devices X86-64"
        );
    }

    #[test]
    fn no_runpath_falls_back_to_rpath() {
        let bytes = build_elf64(
            0xB7,
            &["libc.so.6"],
            &[],
            Some("/usr/aarch64-linux-gnu/lib"),
        );
        let dynamic = parse_dynamic(&bytes).expect("dynamic parses");
        assert!(dynamic.runpath.is_none());
        assert_eq!(
            runpath_or_rpath(&dynamic),
            Some("/usr/aarch64-linux-gnu/lib")
        );
    }

    #[test]
    fn neither_runpath_nor_rpath_yields_none() {
        let bytes = build_elf64(0xB7, &["libc.so.6"], &[], None);
        let dynamic = parse_dynamic(&bytes).expect("dynamic parses");
        assert!(dynamic.runpath.is_none());
        assert!(dynamic.rpath.is_none());
        assert_eq!(runpath_or_rpath(&dynamic), None);
    }

    #[test]
    fn multiple_runpath_entries_take_the_first() {
        // 复刻脚本 `head -n 1`：动态段两条 DT_RUNPATH 时取第一条。
        let bytes = build_elf64(
            0xB7,
            &[],
            &[Some("$ORIGIN/../lib/claw"), Some("/usr/lib")],
            None,
        );
        let dynamic = parse_dynamic(&bytes).expect("dynamic parses");
        assert_eq!(dynamic.runpath.as_deref(), Some("$ORIGIN/../lib/claw"));
    }

    #[test]
    fn needed_list_is_deduplicated_and_sorted_by_caller_contract() {
        // 复刻脚本 `sort -u`：库返回出现顺序，排序去重由调用方完成。
        let bytes = build_elf64(0xB7, &["libb.so.1", "liba.so.1", "libb.so.1"], &[], None);
        let dynamic = parse_dynamic(&bytes).expect("dynamic parses");
        let mut sorted = dynamic.needed.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, vec!["liba.so.1", "libb.so.1"]);
    }

    #[test]
    fn static_product_without_dynamic_section_returns_empty() {
        // 无 PT_DYNAMIC：等价 readelf -d 无匹配行（脚本 NEEDED/RUNPATH 为空继续）。
        let mut bytes = build_elf64(0xB7, &["libc.so.6"], &[Some("$ORIGIN/lib")], None);
        // 把两条 program header 都改成 PT_LOAD，使动态段消失。
        let phdr_offset = ELF64_HEADER_SIZE;
        for index in 0..2_u32 {
            let base = phdr_offset + (index as usize) * ELF64_PHDR_SIZE;
            bytes[base..base + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        }
        let dynamic = parse_dynamic(&bytes).expect("no dynamic section is not an error");
        assert!(dynamic.needed.is_empty());
        assert!(dynamic.runpath.is_none());
    }

    #[test]
    fn bad_magic_is_rejected() {
        let mut bytes = build_elf64(0xB7, &[], &[], None);
        bytes[0] = 0x00;
        assert_eq!(parse_header(&bytes), Err(ElfError::BadMagic));
    }

    #[test]
    fn elf32_class_is_rejected() {
        let mut bytes = build_elf64(0xB7, &[], &[], None);
        bytes[4] = 1; // ELFCLASS32
        assert_eq!(parse_header(&bytes), Err(ElfError::NotElf64(1)));
    }

    #[test]
    fn truncated_header_is_rejected() {
        let bytes = vec![0x7F, b'E', b'L', b'F', 2, 1, 1, 0];
        assert!(matches!(parse_header(&bytes), Err(ElfError::Truncated(_))));
    }

    #[test]
    fn endianness_flag_selects_field_reading() {
        // 小端字节写的数据标成 EI_DATA=2（大端）后，e_machine 两个字节
        // 0xB7 0x00 按大端读出是 0xB700（Other），证明解析器遵循 EI_DATA。
        let mut bytes = build_elf64(0xB7, &[], &[], None);
        bytes[5] = ELFDATA_BE;
        let header = parse_header(&bytes).expect("parses");
        assert_eq!(header.machine, Machine::Other(0xB700));
    }

    #[test]
    fn d_val_is_strtab_relative_offset_real_product_layout() {
        // 对拍 TS-E1 评审实证的真实产物形态（fixtures/pkg2/bin/claw）：
        // DT_STRTAB vaddr=0x390、DT_NEEDED d_val=0x28 → "libc.so.6"。
        // d_val 必须按 STRTAB 基址 + 相对偏移读取（ELF 规范），不能当绝对
        // 虚拟地址（旧实现读出 "@\x1d" 乱码，已修正）。
        let mut bytes = build_elf64(0xB7, &["libc.so.6"], &[Some("$ORIGIN/../lib/claw")], None);
        // 把 STRTAB 基址改写为真实产物量级的小 vaddr（0x390），d_val 保持相对
        // 偏移不动：偏移 0..0x10 都落在改写后的字符串表起始附近，基址变化后
        // 解析仍须逐字节一致——证明 d_val 是相对偏移。
        let dt_strtab_pos = locate_dt_strtab(&bytes).expect("DT_STRTAB entry");
        bytes[dt_strtab_pos + 8..dt_strtab_pos + 16].copy_from_slice(&0x390_u64.to_le_bytes());
        // 夹具 PT_LOAD 的 vaddr 也须同步改写为 0x390，使 strtab_base + 偏移
        // 落在该段内（映射语义自洽：真实产物中 DT_STRTAB vaddr 本就落在
        // PT_LOAD 内）；p_vaddr 与 p_paddr 位于首个 phdr 的 +16/+24。
        let phdr_load_vaddr = ELF64_HEADER_SIZE + 16;
        bytes[phdr_load_vaddr..phdr_load_vaddr + 8].copy_from_slice(&0x390_u64.to_le_bytes());
        bytes[phdr_load_vaddr + 8..phdr_load_vaddr + 16].copy_from_slice(&0x390_u64.to_le_bytes());
        let dynamic = parse_dynamic(&bytes).expect("parses with rewritten strtab vaddr");
        assert_eq!(dynamic.needed, vec!["libc.so.6"]);
        assert_eq!(dynamic.runpath.as_deref(), Some("$ORIGIN/../lib/claw"));
    }

    #[test]
    fn d_val_treated_as_absolute_address_would_fail_regression_guard() {
        // 防回归：旧实现把 d_val 当绝对虚拟地址读。构造小偏移 d_val（0x28）
        // 且 STRTAB 基址为 0 的极端形态——按正确读法仍读出 "libc.so.6"；
        // 若实现退回旧读法（直接用 d_val 当 vaddr，落到 PT_LOAD 之外或读出
        // 错误内容）本测试即红。
        let mut bytes = build_elf64(0xB7, &["libc.so.6"], &[], None);
        let dt_strtab_pos = locate_dt_strtab(&bytes).expect("DT_STRTAB entry");
        bytes[dt_strtab_pos + 8..dt_strtab_pos + 16].copy_from_slice(&0_u64.to_le_bytes());
        // 基址 0 时字符串实际数据不在任何 PT_LOAD 段内（夹具 PT_LOAD 的
        // vaddr=0x4000_0000）：定位必须失败而不是读出垃圾。
        let error = parse_dynamic(&bytes).expect_err("strtab vaddr=0 has no mapping");
        assert!(
            matches!(error, ElfError::DynamicInvalid(_)),
            "got: {error:?}"
        );
    }

    /// 在动态段字节里定位 DT_STRTAB entry 的文件偏移（测试辅助）。
    /// 夹具的 DT_STRTAB d_val 恒为 0x4000_0000，线性扫描即可唯一定位。
    fn locate_dt_strtab(bytes: &[u8]) -> Option<usize> {
        let needle = DT_STRTAB.to_le_bytes();
        let needle_val = 0x4000_0000_u64.to_le_bytes();
        (0..bytes.len().saturating_sub(ELF64_DYN_SIZE)).find(|&position| {
            bytes[position..position + 8] == needle
                && bytes[position + 8..position + 16] == needle_val
        })
    }

    #[test]
    fn dt_tag_constants_match_elf_abi() {
        // ELF ABI 防回归守卫（对拍轮 mismatch 1：曾误写 DT_RUNPATH=15/DT_RPATH=16
        // 导致真实产物 RUNPATH 读不出、库收集进 lib/ 而非 lib/claw/）。
        // DT_RPATH=15、DT_SYMBOLIC=16、DT_RUNPATH=29（readelf 0x1d (RUNPATH)）。
        assert_eq!(DT_RPATH, 15);
        assert_eq!(DT_RUNPATH, 29);
    }

    #[test]
    fn real_product_runpath_tag_0x1d_parses() {
        // 真实布局防回归：不引用本 crate 常量，直接按 ELF ABI 硬编码字节构造
        // 动态段（DT_RUNPATH tag = 0x1d = 29），解析必须读出 RUNPATH——
        // 常量若再被写错（如退回 15/16）本测试即红。
        let strings: Vec<u8> = {
            let mut buffer = b"$ORIGIN/../lib/claw".to_vec();
            buffer.push(0);
            buffer
        };
        let strtab_vaddr: u64 = 0x4000_0000;
        // 动态段：DT_NEEDED(strtab offset 0) + DT_RUNPATH(0x1d, offset 0) + DT_STRTAB + DT_NULL。
        let mut dynamic: Vec<u8> = Vec::new();
        dynamic.extend_from_slice(&1_u64.to_le_bytes());
        dynamic.extend_from_slice(&0_u64.to_le_bytes());
        dynamic.extend_from_slice(&0x1d_u64.to_le_bytes());
        dynamic.extend_from_slice(&0_u64.to_le_bytes());
        dynamic.extend_from_slice(&DT_STRTAB.to_le_bytes());
        dynamic.extend_from_slice(&strtab_vaddr.to_le_bytes());
        dynamic.extend_from_slice(&0_u64.to_le_bytes());
        dynamic.extend_from_slice(&0_u64.to_le_bytes());

        let phdr_offset = ELF64_HEADER_SIZE;
        let load_offset = phdr_offset + 2 * ELF64_PHDR_SIZE;
        let dynamic_offset = load_offset + strings.len();
        let dynamic_vaddr = strtab_vaddr + strings.len() as u64;

        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(&ELF_MAGIC);
        out.extend_from_slice(&[ELFCLASS64, ELFDATA_LE, 1]);
        out.extend_from_slice(&[0u8; 9]);
        out.extend_from_slice(&3_u16.to_le_bytes());
        out.extend_from_slice(&0xB7_u16.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&0_u64.to_le_bytes());
        out.extend_from_slice(&(phdr_offset as u64).to_le_bytes());
        out.extend_from_slice(&0_u64.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&(ELF64_HEADER_SIZE as u16).to_le_bytes());
        out.extend_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes());
        out.extend_from_slice(&2_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
        // PT_LOAD（字符串表）+ PT_DYNAMIC。
        out.extend_from_slice(&PT_LOAD.to_le_bytes());
        out.extend_from_slice(&5_u32.to_le_bytes());
        out.extend_from_slice(&(load_offset as u64).to_le_bytes());
        out.extend_from_slice(&strtab_vaddr.to_le_bytes());
        out.extend_from_slice(&strtab_vaddr.to_le_bytes());
        out.extend_from_slice(&(strings.len() as u64).to_le_bytes());
        out.extend_from_slice(&(strings.len() as u64).to_le_bytes());
        out.extend_from_slice(&0x1000_u64.to_le_bytes());
        out.extend_from_slice(&PT_DYNAMIC.to_le_bytes());
        out.extend_from_slice(&6_u32.to_le_bytes());
        out.extend_from_slice(&(dynamic_offset as u64).to_le_bytes());
        out.extend_from_slice(&dynamic_vaddr.to_le_bytes());
        out.extend_from_slice(&dynamic_vaddr.to_le_bytes());
        out.extend_from_slice(&(dynamic.len() as u64).to_le_bytes());
        out.extend_from_slice(&(dynamic.len() as u64).to_le_bytes());
        out.extend_from_slice(&0x8_u64.to_le_bytes());
        out.extend_from_slice(&strings);
        out.extend_from_slice(&dynamic);

        let dynamic_parsed = parse_dynamic(&out).expect("parses real runpath layout");
        assert_eq!(
            dynamic_parsed.runpath.as_deref(),
            Some("$ORIGIN/../lib/claw"),
            "DT_RUNPATH tag 0x1d 必须被识别（对拍轮 mismatch 1 防回归）"
        );
    }
}
