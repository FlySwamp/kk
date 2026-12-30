//! Puts the icon in the program: the file, the window and the taskbar show it. Windows wants it as a
//! compiled resource, a list of blocks that the linker takes as it is.

use std::io::{Error, ErrorKind, Result};
use std::path::PathBuf;

const ICON: &str = "assets/kk.ico";
const ONE_PICTURE: u16 = 3;
const ALL_PICTURES: u16 = 14;

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-changed=build.rs");
    let resource = resource(&std::fs::read(ICON)?).ok_or(ErrorKind::InvalidData)?;
    let folder = std::env::var_os("OUT_DIR").ok_or(ErrorKind::NotFound)?;
    let path = PathBuf::from(folder).join("kk.res");
    std::fs::write(&path, resource)?;
    let path = path
        .to_str()
        .ok_or_else(|| Error::from(ErrorKind::InvalidFilename))?;
    println!("cargo:rustc-link-arg-bins={path}");
    Ok(())
}

/// An `.ico` starts with a line of 16 bytes for each picture: its last two numbers are the length of
/// the picture and its place. In a program, the number of the picture replaces its place.
fn resource(icon: &[u8]) -> Option<Vec<u8>> {
    let count = u16::from_le_bytes(icon.get(4..6)?.try_into().ok()?);
    let mut all = icon.get(..6)?.to_vec();
    let mut out = Vec::new();
    block(&mut out, 0, 0, &[]);
    for n in 0..count {
        let line = icon.get(6 + 16 * usize::from(n)..)?.get(..16)?;
        let number = |at: usize| {
            let bytes = line.get(at..at + 4)?.try_into().ok()?;
            usize::try_from(u32::from_le_bytes(bytes)).ok()
        };
        let (length, place) = (number(8)?, number(12)?);
        block(
            &mut out,
            ONE_PICTURE,
            n + 1,
            icon.get(place..place + length)?,
        );
        all.extend_from_slice(&line[..12]);
        all.extend((n + 1).to_le_bytes());
    }
    // The first group of a program is its icon.
    block(&mut out, ALL_PICTURES, 1, &all);
    Some(out)
}

fn block(out: &mut Vec<u8>, kind: u16, number: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes());
    for word in [0xffff, kind, 0xffff, number] {
        out.extend(word.to_le_bytes());
    }
    // Neither version, nor language.
    out.extend([0; 16]);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}
