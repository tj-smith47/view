//! The terminfo directories an editor binary searches, read from the binary.
//! unibilium carries its list as one string, in the binary where it is
//! linked in and in its own library where it is not.

use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// The most bytes of one section view reads.
const MAX_SECTION: u64 = 64 << 20;

/// The most wrapper scripts followed to the binary they run.
const MAX_HOPS: usize = 4;

/// The first bytes of a file, enough for any header and wrapper script
/// view reads.
const HEAD: u64 = 4096;

const ELF_MAGIC: &[u8] = b"\x7fELF";
const MACHO_MAGIC: &[u8] = &[0xcf, 0xfa, 0xed, 0xfe];
const SHT_DYNAMIC: u32 = 6;
const DT_NEEDED: u64 = 1;
const DT_RPATH: u64 = 15;
const DT_RUNPATH: u64 = 29;
const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_DYLIB: u32 = 0xc;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;

/// The list unibilium searches for the editor at `engine`, or `None` where
/// neither the binary nor the library it loads names one view can read.
pub(super) fn dirs_of(engine: &Path) -> Option<OsString> {
    let (binary, head) = through_wrappers(engine)?;
    let image = Image::read(&binary, &head)?;
    if let Some(list) = dir_list(&image.strings) {
        return Some(list);
    }
    let library = image.unibilium(&binary)?;
    let head = read_head(&library)?;
    dir_list(&Image::read(&library, &head)?.strings)
}

/// The binary `engine` runs, through wrapper scripts whose one command is
/// `exec` of an absolute path, with its first bytes.
fn through_wrappers(engine: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let mut path = std::fs::canonicalize(engine).ok()?;
    for _ in 0..MAX_HOPS {
        let head = read_head(&path)?;
        if !head.starts_with(b"#!") {
            return Some((path, head));
        }
        path = std::fs::canonicalize(exec_target(&head)?).ok()?;
    }
    None
}

fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    File::open(path)
        .ok()?
        .take(HEAD)
        .read_to_end(&mut head)
        .ok()?;
    Some(head)
}

/// The binary a script whose one command is `exec /path ...` runs. A
/// script doing anything else names no binary view can know without
/// running it.
fn exec_target(script: &[u8]) -> Option<PathBuf> {
    let text = std::str::from_utf8(script).ok()?;
    let mut commands = text
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let command = commands.next()?;
    if commands.next().is_some() {
        return None;
    }
    let mut words = command.split_whitespace();
    if words.next()? != "exec" {
        return None;
    }
    let target = words.next()?.trim_matches(['"', '\'']);
    target.starts_with('/').then(|| PathBuf::from(target))
}

/// The first string in `strings` that is a `:`-separated list of
/// absolute terminfo directories.
fn dir_list(strings: &[u8]) -> Option<OsString> {
    memchr::memmem::find_iter(strings, b"/terminfo").find_map(|at| {
        let start = memchr::memrchr(0, &strings[..at]).map_or(0, |nul| nul + 1);
        let end = memchr::memchr(0, &strings[at..]).map_or(strings.len(), |len| at + len);
        let list = &strings[start..end];
        list.split(|&byte| byte == b':')
            .all(|dir| {
                dir.starts_with(b"/")
                    && dir.ends_with(b"terminfo")
                    && dir.iter().all(u8::is_ascii_graphic)
            })
            .then(|| OsString::from_vec(list.to_vec()))
    })
}

/// What view reads of a binary: its read-only strings, the libraries it
/// loads, and where the loader looks for them.
#[derive(Debug, Default)]
struct Image {
    strings: Vec<u8>,
    needed: Vec<String>,
    rpath: Vec<String>,
    runpath: Vec<String>,
}

impl Image {
    /// A 64-bit little-endian ELF or Mach-O image, the layouts nvim's
    /// release and package builds ship in. Any other file is no image.
    fn read(path: &Path, head: &[u8]) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        if head.starts_with(ELF_MAGIC) && head.get(4..6) == Some(&[2, 1]) {
            elf(&mut file, head)
        } else if head.starts_with(MACHO_MAGIC) {
            macho(&mut file, head)
        } else {
            None
        }
    }

    /// The unibilium library the binary at `binary` loads, found the way
    /// the loader finds it.
    fn unibilium(&self, binary: &Path) -> Option<PathBuf> {
        let name = self
            .needed
            .iter()
            .find(|name| name.contains("libunibilium"))?;
        if name.starts_with('/') {
            return Some(PathBuf::from(name));
        }
        let origin = binary.parent()?.to_string_lossy().into_owned();
        let library_path = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        // ponytail: the directories /etc/ld.so.conf adds are not read; a
        // library found only there gets the release list
        let arch = std::env::consts::ARCH;
        let system = [
            format!("/lib/{arch}-linux-gnu"),
            format!("/usr/lib/{arch}-linux-gnu"),
            "/lib64".into(),
            "/usr/lib64".into(),
            "/lib".into(),
            "/usr/lib".into(),
            "/usr/local/lib".into(),
        ];
        let rpath = if self.runpath.is_empty() {
            &self.rpath[..]
        } else {
            &[]
        };
        rpath
            .iter()
            .flat_map(|list| list.split(':'))
            .chain(library_path.split(':'))
            .chain(self.runpath.iter().flat_map(|list| list.split(':')))
            .map(|dir| {
                dir.replace("${ORIGIN}", &origin)
                    .replace("$ORIGIN", &origin)
            })
            .chain(system)
            .filter(|dir| !dir.is_empty())
            .map(|dir| Path::new(&dir).join(name))
            .find(|path| path.is_file())
    }
}

fn read_at(file: &mut File, offset: u64, len: u64) -> Option<Vec<u8>> {
    if len > MAX_SECTION {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = vec![0; usize::try_from(len).ok()?];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The NUL-terminated string at `at`.
fn c_str(bytes: &[u8], at: usize) -> Option<&[u8]> {
    let tail = bytes.get(at..)?;
    Some(&tail[..memchr::memchr(0, tail)?])
}

/// One ELF section header: name, type, file offset, size, link.
struct Section {
    name: u32,
    kind: u32,
    offset: u64,
    size: u64,
    link: u32,
}

fn elf(file: &mut File, head: &[u8]) -> Option<Image> {
    let table_at = u64_at(head, 0x28)?;
    let entry = usize::from(u16_at(head, 0x3a)?);
    let count = usize::from(u16_at(head, 0x3c)?);
    let names_index = usize::from(u16_at(head, 0x3e)?);
    let table = read_at(file, table_at, u64::try_from(entry * count).ok()?)?;
    let section = |index: usize| -> Option<Section> {
        let header = table.get(index * entry..(index + 1) * entry)?;
        Some(Section {
            name: u32_at(header, 0)?,
            kind: u32_at(header, 4)?,
            offset: u64_at(header, 24)?,
            size: u64_at(header, 32)?,
            link: u32_at(header, 40)?,
        })
    };
    let names = section(names_index)?;
    let names = read_at(file, names.offset, names.size)?;
    let mut image = Image::default();
    for index in 0..count {
        let header = section(index)?;
        if c_str(&names, usize::try_from(header.name).ok()?) == Some(b".rodata") {
            image.strings = read_at(file, header.offset, header.size)?;
        }
        if header.kind != SHT_DYNAMIC {
            continue;
        }
        let dynamic = read_at(file, header.offset, header.size)?;
        let strtab = section(usize::try_from(header.link).ok()?)?;
        let strtab = read_at(file, strtab.offset, strtab.size)?;
        for entry in dynamic.as_chunks::<16>().0 {
            let tag = u64_at(entry, 0)?;
            let value = || -> Option<String> {
                let at = usize::try_from(u64_at(entry, 8)?).ok()?;
                Some(String::from_utf8_lossy(c_str(&strtab, at)?).into_owned())
            };
            match tag {
                0 => break,
                DT_NEEDED => image.needed.extend(value()),
                DT_RPATH => image.rpath.extend(value()),
                DT_RUNPATH => image.runpath.extend(value()),
                _ => {}
            }
        }
    }
    Some(image)
}

fn macho(file: &mut File, head: &[u8]) -> Option<Image> {
    let count = u32_at(head, 16)?;
    let commands = read_at(file, 32, u64::from(u32_at(head, 20)?))?;
    let mut image = Image::default();
    let mut at = 0;
    for _ in 0..count {
        let kind = u32_at(&commands, at)?;
        let size = usize::try_from(u32_at(&commands, at + 4)?).ok()?;
        let command = commands.get(at..at + size)?;
        match kind {
            LC_SEGMENT_64 => {
                for index in 0..usize::try_from(u32_at(command, 64)?).ok()? {
                    let section = command.get(72 + 80 * index..72 + 80 * (index + 1))?;
                    if section.starts_with(b"__cstring\0") && section[16..].starts_with(b"__TEXT\0")
                    {
                        let offset = u64::from(u32_at(section, 48)?);
                        image.strings = read_at(file, offset, u64_at(section, 40)?)?;
                    }
                }
            }
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
                let name = c_str(command, usize::try_from(u32_at(command, 8)?).ok()?)?;
                image
                    .needed
                    .push(String::from_utf8_lossy(name).into_owned());
            }
            _ => {}
        }
        at += size;
    }
    Some(image)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const LIST: &[u8] = b"/opt/x/share/terminfo:/etc/terminfo";

    /// An ELF image with a `.rodata` holding `rodata` and a dynamic
    /// section naming `needed` and `runpath`.
    fn elf_image(rodata: &[u8], needed: &str, runpath: &str) -> Vec<u8> {
        let shstrtab = b"\0.shstrtab\0.rodata\0.dynstr\0.dynamic\0".to_vec();
        let mut dynstr = vec![0];
        let mut dynamic = Vec::new();
        for (tag, value) in [(DT_NEEDED, needed), (DT_RUNPATH, runpath)] {
            if value.is_empty() {
                continue;
            }
            dynamic.extend(tag.to_le_bytes());
            dynamic.extend((dynstr.len() as u64).to_le_bytes());
            dynstr.extend(value.as_bytes());
            dynstr.push(0);
        }
        dynamic.extend([0; 16]);
        let mut image = vec![0; 64];
        image[..4].copy_from_slice(ELF_MAGIC);
        image[4..6].copy_from_slice(&[2, 1]);
        // name offset in .shstrtab, type, contents, link
        let parts: [(u32, u32, &[u8], u32); 4] = [
            (1, 3, &shstrtab, 0),
            (11, 1, rodata, 0),
            (19, 3, &dynstr, 0),
            (27, SHT_DYNAMIC, &dynamic, 3),
        ];
        let mut table = vec![0; 64];
        for (name, kind, bytes, link) in parts {
            let mut header = vec![0; 64];
            header[..4].copy_from_slice(&name.to_le_bytes());
            header[4..8].copy_from_slice(&kind.to_le_bytes());
            header[24..32].copy_from_slice(&(image.len() as u64).to_le_bytes());
            header[32..40].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            header[40..44].copy_from_slice(&link.to_le_bytes());
            table.extend(header);
            image.extend(bytes);
        }
        let table_at = image.len() as u64;
        image.extend(table);
        image[0x28..0x30].copy_from_slice(&table_at.to_le_bytes());
        image[0x3a..0x3c].copy_from_slice(&64_u16.to_le_bytes());
        image[0x3c..0x3e].copy_from_slice(&5_u16.to_le_bytes());
        image[0x3e..0x40].copy_from_slice(&1_u16.to_le_bytes());
        image
    }

    /// A Mach-O image with a `__TEXT,__cstring` holding `cstring` and a
    /// load command for `dylib` when one is given.
    fn macho_image(cstring: &[u8], dylib: Option<&str>) -> Vec<u8> {
        let mut commands = Vec::new();
        let mut segment = vec![0; 72 + 80];
        segment[..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
        segment[4..8].copy_from_slice(&(152_u32).to_le_bytes());
        segment[8..14].copy_from_slice(b"__TEXT");
        segment[64..68].copy_from_slice(&1_u32.to_le_bytes());
        segment[72..81].copy_from_slice(b"__cstring");
        segment[88..94].copy_from_slice(b"__TEXT");
        segment[112..120].copy_from_slice(&(cstring.len() as u64).to_le_bytes());
        commands.push(segment);
        if let Some(dylib) = dylib {
            let mut load = vec![0; 24];
            load[..4].copy_from_slice(&LC_LOAD_DYLIB.to_le_bytes());
            load[8..12].copy_from_slice(&24_u32.to_le_bytes());
            load.extend(dylib.as_bytes());
            load.resize((load.len() + 8) & !7, 0);
            let size = load.len() as u32;
            load[4..8].copy_from_slice(&size.to_le_bytes());
            commands.push(load);
        }
        let sizes: usize = commands.iter().map(Vec::len).sum();
        let mut image = vec![0; 32];
        image[..4].copy_from_slice(MACHO_MAGIC);
        image[16..20].copy_from_slice(&(commands.len() as u32).to_le_bytes());
        image[20..24].copy_from_slice(&(sizes as u32).to_le_bytes());
        let strings_at = (32 + sizes) as u32;
        commands[0][72 + 48..72 + 52].copy_from_slice(&strings_at.to_le_bytes());
        image.extend(commands.concat());
        image.extend(cstring);
        image
    }

    fn write(path: &Path, bytes: &[u8]) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
        path.to_path_buf()
    }

    fn rodata_with(list: &[u8]) -> Vec<u8> {
        [
            &b"\0using terminfo database\0/usr/share/terminfo/x\0"[..],
            list,
            b"\0tail\0",
        ]
        .concat()
    }

    #[test]
    fn an_elf_editor_names_the_list_its_strings_carry() {
        let root = view_test_support::ScratchDir::new("engine-elf").unwrap();
        let bin = write(
            &root.join("bin/nvim"),
            &elf_image(&rodata_with(LIST), "libc.so.6", ""),
        );
        assert_eq!(dirs_of(&bin), Some(OsString::from_vec(LIST.to_vec())));
    }

    #[test]
    fn the_editors_own_list_is_the_one_its_keys_are_named_from() {
        let root = view_test_support::ScratchDir::new("engine-dirs").unwrap();
        let bin = write(
            &root.join("bin/nvim"),
            &elf_image(&rodata_with(LIST), "libc.so.6", ""),
        );
        assert_eq!(
            super::super::engine_dirs(&bin),
            OsString::from_vec(LIST.to_vec())
        );
    }

    #[test]
    fn an_elf_editor_linking_unibilium_names_the_librarys_list() {
        let root = view_test_support::ScratchDir::new("engine-elf-lib").unwrap();
        write(
            &root.join("lib/libunibilium.so.4"),
            &elf_image(&rodata_with(LIST), "", ""),
        );
        let bin = write(
            &root.join("bin/nvim"),
            &elf_image(
                b"\0no list\0",
                "libunibilium.so.4",
                "/nowhere:$ORIGIN/../lib",
            ),
        );
        assert_eq!(dirs_of(&bin), Some(OsString::from_vec(LIST.to_vec())));
        let unfound = write(
            &root.join("bin/nvim-unfound"),
            &elf_image(b"\0no list\0", "libunibilium.so.4", "/nowhere"),
        );
        assert_eq!(dirs_of(&unfound), None);
    }

    #[test]
    fn a_macho_editor_names_its_own_list_or_its_dylibs() {
        let root = view_test_support::ScratchDir::new("engine-macho").unwrap();
        let bin = write(
            &root.join("release/nvim"),
            &macho_image(&rodata_with(LIST), None),
        );
        assert_eq!(dirs_of(&bin), Some(OsString::from_vec(LIST.to_vec())));
        let dylib = write(
            &root.join("opt/unibilium/lib/libunibilium.4.dylib"),
            &macho_image(&rodata_with(b"/opt/x/terminfo:/usr/share/terminfo"), None),
        );
        let brew = write(
            &root.join("Cellar/nvim"),
            &macho_image(b"\0none\0", Some(dylib.to_str().unwrap())),
        );
        assert_eq!(
            dirs_of(&brew),
            Some(OsString::from("/opt/x/terminfo:/usr/share/terminfo"))
        );
        let rpath = write(
            &root.join("Cellar/nvim-rpath"),
            &macho_image(b"\0none\0", Some("@rpath/libunibilium.4.dylib")),
        );
        assert_eq!(dirs_of(&rpath), None);
    }

    #[test]
    fn a_wrapper_whose_one_command_is_exec_names_the_binary_it_runs() {
        let root = view_test_support::ScratchDir::new("engine-wrap").unwrap();
        let bin = write(
            &root.join("bin/nvim"),
            &elf_image(&rodata_with(LIST), "", ""),
        );
        let one = format!(
            "#!/bin/sh\n# runs the editor\n\nexec \"{}\" \"$@\"\n",
            bin.display()
        );
        let wrapper = write(&root.join("wrap/nvim"), one.as_bytes());
        assert_eq!(dirs_of(&wrapper), Some(OsString::from_vec(LIST.to_vec())));
        let twice = format!("#!/bin/sh\nexec {} \"$@\"\n", wrapper.display());
        let outer = write(&root.join("wrap2/nvim"), twice.as_bytes());
        assert_eq!(dirs_of(&outer), Some(OsString::from_vec(LIST.to_vec())));
        for script in [
            format!("#!/bin/sh\nexport A=1\nexec {} \"$@\"\n", bin.display()),
            "#!/bin/sh\nexec nvim \"$@\"\n".into(),
            format!("#!/bin/sh\n{} \"$@\"\n", bin.display()),
        ] {
            let refused = write(&root.join("wrap3/nvim"), script.as_bytes());
            assert_eq!(dirs_of(&refused), None, "{script}");
        }
    }

    #[test]
    fn a_list_is_absolute_terminfo_directories_and_nothing_else() {
        for (strings, list) in [
            (&b"\0/usr/share/terminfo\0"[..], Some("/usr/share/terminfo")),
            (
                b"x/terminfo:/etc/terminfo\0/etc/terminfo:/lib/terminfo",
                Some("/etc/terminfo:/lib/terminfo"),
            ),
            (b"\0/usr/share/terminfo/x\0", None),
            (b"\0/etc/terminfo::/lib/terminfo\0", None),
            (b"\0/etc/terminfo:/lib/terminfo info\0", None),
        ] {
            assert_eq!(dir_list(strings), list.map(OsString::from), "{strings:?}");
        }
    }
}
