//! On which disk the videos already received are kept. A movie can be larger than what is left beside
//! the data of KK, while another disk of the PC is almost empty.

use std::path::{Path, PathBuf};

use film_core::Core;
use film_core::error::Result;
use serde_json::{Value, json};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Storage::FileSystem::{
    BusTypeUsb, CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
};
use windows::core::HSTRING;

use crate::prefs::CLIENT;

const KEY: &str = "videos";
/// With this much room, the disk of the data is as good as any other.
const ENOUGH: u64 = 60_000_000_000;
/// `DRIVE_FIXED` of Windows: neither a USB key nor the network.
const FIXED: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disk {
    /// `F:\\`
    pub root: String,
    pub free: u64,
    /// It can be unplugged, and it is for something else: only the user chooses it.
    pub external: bool,
}

/// The disks inside this PC.
pub fn all() -> Vec<Disk> {
    // SAFETY: only reads which letters are used.
    let used = unsafe { GetLogicalDrives() };
    let letters = (b'A'..=b'Z').enumerate();
    letters
        .filter(|(n, _)| used & (1 << n) != 0)
        .filter_map(|(_, letter)| {
            let root = format!("{}:\\", char::from(letter));
            let name = HSTRING::from(&root);
            let mut free = 0;
            // SAFETY: a name that ends with zero, and a number that is ours.
            let there = unsafe {
                GetDriveTypeW(&name) == FIXED
                    && GetDiskFreeSpaceExW(&name, Some(&raw mut free), None, None).is_ok()
            };
            there.then(|| Disk {
                root,
                free,
                external: is_external(char::from(letter)),
            })
        })
        .collect()
}

/// A disk in a USB box says `FIXED` too: only its cable tells.
fn is_external(letter: char) -> bool {
    let name = HSTRING::from(format!(r"\\.\{letter}:"));
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut about = STORAGE_DEVICE_DESCRIPTOR::default();
    // SAFETY: asks what the disk is, without a right to read it. The sizes are those of the values.
    unsafe {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let usual = FILE_FLAGS_AND_ATTRIBUTES::default();
        let Ok(disk) = CreateFileW(&name, 0, share, None, OPEN_EXISTING, usual, None) else {
            return false;
        };
        let told = DeviceIoControl(
            disk,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of_val(&query) as u32,
            Some((&raw mut about).cast()),
            size_of_val(&about) as u32,
            None,
            None,
        );
        let _ = CloseHandle(disk);
        told.is_ok() && about.BusType == BusTypeUsb
    }
}

fn holds(disk: &Disk, folder: &Path) -> bool {
    let folder = folder.to_string_lossy().to_uppercase();
    folder.starts_with(&disk.root)
}

/// The disk to use: the chosen one while it is there, else the one of the data when it has room, else
/// the one with the most room inside this PC.
pub fn pick<'a>(disks: &'a [Disk], data: &Path, chosen: Option<&str>) -> Option<&'a Disk> {
    let chosen = disks.iter().find(|disk| Some(&*disk.root) == chosen);
    let own = disks.iter().find(|disk| holds(disk, data));
    let own = own.filter(|disk| disk.free >= ENOUGH);
    let inside = disks.iter().filter(|disk| !disk.external);
    let largest = inside.max_by_key(|disk| disk.free);
    chosen.or(own).or(largest)
}

/// `None` is beside the data.
fn folder(disk: &Disk, data: &Path) -> Option<PathBuf> {
    (!holds(disk, data)).then(|| Path::new(&disk.root).join("KK videos"))
}

async fn chosen(core: &Core) -> Option<String> {
    let kept = core.client_state(CLIENT, KEY).await.ok()?;
    kept.get("disk").and_then(Value::as_str).map(str::to_owned)
}

/// Before the first video.
pub async fn settle(core: &Core, data: &Path) {
    // The videos of a test stay with its data.
    if cfg!(feature = "driver") {
        return;
    }
    let (disks, chosen) = (all(), chosen(core).await);
    if let Some(disk) = pick(&disks, data, chosen.as_deref()) {
        core.keep_videos_in(folder(disk, data)).await;
    }
}

pub async fn choose(core: &Core, data: &Path, disk: &Disk) -> Result<()> {
    let value = json!({ "disk": disk.root });
    core.set_client_state(CLIENT, KEY, &value).await?;
    core.keep_videos_in(folder(disk, data)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_full_disk_leaves_the_videos_to_another() {
        let disk = |root: &str, gigabytes: u64| Disk {
            root: root.to_owned(),
            free: gigabytes * 1_000_000_000,
            external: false,
        };
        let data = Path::new(r"C:\Users\me\AppData\Local\film");
        let two = |c, f| [disk(r"C:\", c), disk(r"F:\", f)];
        let picked = |disks: &[Disk], chosen| pick(disks, data, chosen).map(|d| d.root.clone());
        assert_eq!(picked(&two(5, 356), None).as_deref(), Some(r"F:\"));
        assert_eq!(picked(&two(200, 356), None).as_deref(), Some(r"C:\"));
        assert_eq!(picked(&two(5, 2), None).as_deref(), Some(r"C:\"));
        assert_eq!(picked(&two(5, 356), Some(r"C:\")).as_deref(), Some(r"C:\"));
        assert_eq!(picked(&two(5, 356), Some(r"G:\")).as_deref(), Some(r"F:\"));
        let mut usb = two(5, 356);
        usb[1].external = true;
        assert_eq!(picked(&usb, None), Some(usb[0].root.clone()));
        assert_eq!(picked(&usb, Some(&usb[1].root)), Some(usb[1].root.clone()));
        assert_eq!(folder(&disk(r"C:\", 5), data), None);
        let there = folder(&disk(r"F:\", 5), data);
        assert_eq!(there.as_deref(), Some(Path::new(r"F:\KK videos")));
        assert!(all().iter().all(|disk| disk.root.len() == 3));
    }
}
