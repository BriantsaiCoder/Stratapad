//! Only the explicit Windows benchmark uses device discovery.
use super::{File, FixtureError, Path, PathBuf, io};
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use std::{
    ffi::{OsString, c_void},
    ptr::{null, null_mut},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFinalPathNameByHandleW(
        handle: *mut std::ffi::c_void,
        path: *mut u16,
        len: u32,
        flags: u32,
    ) -> u32;
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn DeviceIoControl(
        handle: *mut c_void,
        code: u32,
        input: *mut c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}
#[cfg(test)]
impl FixtureError {
    pub(super) fn is_policy_refusal(&self) -> bool {
        match self {
            Self::VolumePolicy(_) => true,
            Self::Access { source, .. } | Self::DeviceNode { source, .. } => {
                source.is_policy_refusal()
            }
            _ => false,
        }
    }
}

// A drive letter is only a hint. Junctions and layered storage prevent
// using the root drive type as a guarantee of mapping safety.
pub(crate) fn drive_hint(path: &Path) -> crate::Drive {
    use crate::Drive;
    use std::path::{Component, Prefix};
    let Ok(path) = std::path::absolute(path) else {
        return Drive::Unknown;
    };
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Drive::Unknown;
    };
    let letter = match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => return Drive::Remote,
        Prefix::Disk(c) | Prefix::VerbatimDisk(c) => c,
        _ => return Drive::Unknown,
    };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // SAFETY: This is a live NUL-terminated UTF-16 drive root.
    match unsafe { GetDriveTypeW(root.as_ptr()) } {
        3 => Drive::Fixed,
        4 => Drive::Remote,
        2 | 5 | 6 => Drive::Other,
        _ => Drive::Unknown,
    }
}

#[test]
fn network_paths_need_no_drive_query() {
    for path in [r"\\server\share\file", r"\\?\UNC\server\share\file"] {
        assert_eq!(drive_hint(Path::new(path)), crate::Drive::Remote);
    }
}

fn check_drive_type(kind: u32) -> Result<(), FixtureError> {
    match kind {
        3 => Ok(()), // DRIVE_FIXED
        2 | 4..=6 => Err(FixtureError::VolumePolicy(format!(
            "non-fixed drive type={kind}"
        ))),
        _ => {
            let reason = match kind {
                0 => "DRIVE_UNKNOWN (cannot determine drive type)",
                1 => "DRIVE_NO_ROOT_DIR (invalid root path)",
                _ => "unexpected drive type",
            };
            Err(FixtureError::VolumeQuery(format!(
                "GetDriveTypeW returned {kind}: {reason}"
            )))
        }
    }
}

fn check_hotplug([size, flags]: [u32; 2]) -> Result<(), FixtureError> {
    if size != 8 {
        return Err(FixtureError::VolumeQuery(format!(
            "hotplug info size {size}, expected 8"
        )));
    }
    // Three media/device flags, excluding WriteCacheEnableOverride.
    if flags & 0x00ff_ffff != 0 {
        return Err(FixtureError::VolumePolicy(format!(
            "hotplug flags={flags:#x}"
        )));
    }
    Ok(())
}

pub(super) fn require_fixed_volume(file: &File, filename: &Path) -> Result<(), FixtureError> {
    const VOLUME_NAME_GUID: u32 = 1;
    let mut path = vec![0u16; 32768];
    // SAFETY: File owns a live handle. The writable length is in UTF-16 units.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if n == 0 {
        return Err(
            FixtureError::Io(io::Error::last_os_error()).at("resolve volume GUID", filename)
        );
    }
    if n >= path.len() {
        return Err(FixtureError::VolumeQuery(format!(
            "volume GUID path requires {n} UTF-16 units"
        )));
    }
    let end = path[..n]
        .windows(2)
        .position(|pair| pair == [b'}' as u16, b'\\' as u16])
        .ok_or_else(|| FixtureError::VolumeQuery("missing volume GUID root".into()))?
        + 2;
    path[end] = 0;
    let root = PathBuf::from(OsString::from_wide(&path[..end - 1]));
    // SAFETY: The volume GUID root ends with a backslash and a NUL in this buffer.
    check_drive_type(unsafe { GetDriveTypeW(path.as_ptr()) })
        .map_err(|e| e.at("check drive type", &root))?;
    let volume = File::options()
        .access_mode(0)
        .open(&root)
        .map_err(|e| FixtureError::Io(e).at("open volume", &root))?;
    const IOCTL_STORAGE_GET_HOTPLUG_INFO: u32 = 2_952_212;
    const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 5_636_096;
    let hotplug = query::<2>(&volume, IOCTL_STORAGE_GET_HOTPLUG_INFO)
        .map_err(|e| FixtureError::Io(e).at("query hotplug info", &root))?;
    check_hotplug(hotplug).map_err(|e| e.at("check hotplug info", &root))?;
    // VOLUME_DISK_EXTENTS has an eight-byte aligned DISK_EXTENT array.
    // Multi-disk, unknown and incomplete results cannot establish stability.
    let extents = query::<8>(&volume, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS)
        .map_err(|e| FixtureError::Io(e).at("query volume disk extents", &root))?;
    if extents[0] != 1 {
        return Err(FixtureError::VolumeQuery(format!(
            "expected one disk extent, got {}",
            extents[0]
        ))
        .at("check single extent", &root));
    }
    check_disk(extents[2]).map_err(|e| e.at("verify backing disk", &root))
}

// These IOCTLs return only fixed-size integer records. No buffer escapes.
fn query<const N: usize>(file: &File, code: u32) -> io::Result<[u32; N]> {
    let mut info = [0u32; N];
    let len = size_of_val(&info) as u32;
    let mut returned = 0;
    // SAFETY: The handle is synchronous, info owns len bytes and returned
    // remains writable for the call. None of the control codes take input.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            code,
            null_mut(),
            0,
            info.as_mut_ptr().cast(),
            len,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned != len {
        return Err(io::Error::other(format!(
            "device response length {returned}, expected {len}"
        )));
    }
    Ok(info)
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    fn CM_Get_Device_Interface_ListW(
        class: *const [u32; 4],
        id: *const u16,
        buffer: *mut u16,
        count: u32,
        flags: u32,
    ) -> u32;
    fn CM_Get_Device_Interface_PropertyW(
        path: *const u16,
        key: *const [u32; 5],
        kind: *mut u32,
        buffer: *mut u8,
        size: *mut u32,
        flags: u32,
    ) -> u32;
    fn CM_Locate_DevNodeW(node: *mut u32, id: *const u16, flags: u32) -> u32;
    fn CM_Get_Parent(parent: *mut u32, node: u32, flags: u32) -> u32;
    fn CM_Get_DevNode_Registry_PropertyW(
        node: u32,
        property: u32,
        kind: *mut u32,
        buffer: *mut c_void,
        size: *mut u32,
        flags: u32,
    ) -> u32;
}

fn config(status: u32, operation: &str) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("{operation}: CONFIGRET {status}")))
    }
}

fn interface_list_result(number: u32, status: u32) -> io::Result<()> {
    config(status, &format!("list interfaces for disk {number}"))
}

fn check_disk(number: u32) -> Result<(), FixtureError> {
    // GUID_DEVINTERFACE_DISK, little-endian Windows GUID layout.
    const DISK: [u32; 4] = [0x53f56307, 0x11d0b6bf, 0xa000f294, 0x8bfb1ec9];
    let mut paths = vec![0u16; 32768];
    interface_list_result(
        number,
        // SAFETY: DISK is a 16-byte GUID. The OS writes at most paths.len()
        // UTF-16 units into the caller-owned buffer. Zero flags means present only.
        unsafe {
            CM_Get_Device_Interface_ListW(&DISK, null(), paths.as_mut_ptr(), paths.len() as u32, 0)
        },
    )?;
    let candidates = paths
        .split_inclusive(|&c| c == 0)
        .take_while(|s| s.len() > 1);
    find_disk(
        candidates,
        number,
        |path| {
            const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 2_953_344;
            const FILE_DEVICE_DISK: u32 = 7;
            let device = File::options()
                .access_mode(0)
                .open(path)
                .map_err(|e| FixtureError::Io(e).at("open disk interface", path))?;
            let id = query::<3>(&device, IOCTL_STORAGE_GET_DEVICE_NUMBER)
                .map_err(|e| FixtureError::Io(e).at("get disk number", path))?;
            Ok((id[0] == FILE_DEVICE_DISK).then_some((id[1], device)))
        },
        |name, device| {
            check_local_disk(&device)?;
            check_policy(name)
        },
    )
}

fn check_local_disk(device: &File) -> Result<(), FixtureError> {
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002d_1400;
    // STORAGE_PROPERTY_QUERY: StorageDeviceProperty, PropertyStandardQuery, no parameters.
    let mut input = [0u32; 3];
    let mut descriptor = [0u32; 1024];
    let mut returned = 0;
    // SAFETY: The matched disk handle is synchronous. Both aligned buffers and
    // the byte count remain valid for this call. No descriptor pointers escape.
    let ok = unsafe {
        DeviceIoControl(
            device.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            input.as_mut_ptr().cast(),
            size_of_val(&input) as u32,
            descriptor.as_mut_ptr().cast(),
            size_of_val(&descriptor) as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // STORAGE_DEVICE_DESCRIPTOR: Version, Size and BusType at offsets 0, 4 and 28.
    if descriptor[0] < 32
        || descriptor[1] < descriptor[0]
        || returned < descriptor[1]
        || returned > size_of_val(&descriptor) as u32
    {
        return Err(FixtureError::VolumeQuery(format!(
            "invalid storage descriptor version={}, size={}, returned={returned}",
            descriptor[0], descriptor[1]
        )));
    }
    check_bus(descriptor[7])
}

fn check_bus(bus: u32) -> Result<(), FixtureError> {
    // Limit M0 to ATA, SATA and NVMe. Even fixed disks may be network-backed.
    match bus {
        3 | 11 | 17 => Ok(()),
        _ => Err(FixtureError::VolumePolicy(format!(
            "unsupported storage bus {bus}"
        ))),
    }
}

fn find_disk<'a, T>(
    candidates: impl Iterator<Item = &'a [u16]>,
    number: u32,
    identify: impl Fn(&Path) -> Result<Option<(u32, T)>, FixtureError>,
    verify: impl FnOnce(&[u16], T) -> Result<(), FixtureError>,
) -> Result<(), FixtureError> {
    let mut last_error = None;
    for name in candidates {
        let Some(units) = name.strip_suffix(&[0]) else {
            return Err(FixtureError::VolumeQuery(format!(
                "unterminated disk interface while looking for disk {number}"
            )));
        };
        let path = PathBuf::from(OsString::from_wide(units));
        // An unrelated interface can disappear between enumeration and open.
        // Never continue past a policy failure on the matching device.
        match identify(&path) {
            Ok(Some((id, device))) if id == number => {
                return verify(name, device).map_err(|e| {
                    e.at(
                        format!("check storage bus and removal policy for disk {number}"),
                        &path,
                    )
                });
            }
            Ok(_) => {}
            Err(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(source) => Err(FixtureError::DiskLookup {
            number,
            source: Box::new(source),
        }),
        None => Err(io::Error::other(format!("no interface for disk {number}")).into()),
    }
}

fn check_policy(name: &[u16]) -> Result<(), FixtureError> {
    // DEVPKEY_Device_InstanceId: GUID and property ID in Windows memory order.
    const INSTANCE: [u32; 5] = [0x78c34fc8, 0x4aca104a, 0x4d52a49e, 0x576e9952, 256];
    let mut id = [0u16; 201];
    let mut size = size_of_val(&id) as u32;
    let mut kind = 0;
    if name.last() != Some(&0) {
        return Err(FixtureError::VolumeQuery(
            "unterminated policy interface".into(),
        ));
    }
    config(
        // SAFETY: name ends in NUL. INSTANCE is a 20-byte DEVPROPKEY. The
        // caller owns id and both writable metadata words throughout the call.
        unsafe {
            CM_Get_Device_Interface_PropertyW(
                name.as_ptr(),
                &INSTANCE,
                &mut kind,
                id.as_mut_ptr().cast(),
                &mut size,
                0,
            )
        },
        "get disk instance ID",
    )?;
    if kind != 18
        || size < 4
        || size > size_of_val(&id) as u32
        || !size.is_multiple_of(2)
        || id[0] == 0
        || id[size as usize / 2 - 1] != 0
    {
        return Err(FixtureError::VolumeQuery(format!(
            "invalid disk instance ID, type={kind}, bytes={size}"
        )));
    }
    let mut node = 0;
    config(
        // SAFETY: id is a verified, nonempty NUL-terminated UTF-16 instance
        // identifier. The returned DEVINST is an opaque value, not an owned handle.
        unsafe { CM_Locate_DevNodeW(&mut node, id.as_ptr(), 0) },
        "locate disk device",
    )?;
    let mut root = 0;
    config(
        // SAFETY: A null ID requests the PnP root. The caller owns the output word.
        unsafe { CM_Locate_DevNodeW(&mut root, null(), 0) },
        "locate device tree root",
    )?;
    check_chain(node, root, read_policy, |child| {
        let mut parent = 0;
        config(
            // SAFETY: child is a DEVINST value. The API borrows parent only for this call.
            unsafe { CM_Get_Parent(&mut parent, child, 0) },
            "get parent device",
        )?;
        Ok(parent)
    })
}

fn check_chain(
    mut node: u32,
    root: u32,
    check: impl Fn(u32) -> Result<(), FixtureError>,
    parent: impl Fn(u32) -> io::Result<u32>,
) -> Result<(), FixtureError> {
    // A controller or dock can be removable even when its child disk is fixed.
    // Bound traversal and fail closed on disappearing nodes or inconsistent trees.
    for depth in 0..64 {
        let context = |operation, source| FixtureError::DeviceNode {
            operation,
            node,
            depth,
            source: Box::new(source),
        };
        check(node).map_err(|e| context("query policy for", e))?;
        if node == root {
            return Ok(());
        }
        node = parent(node).map_err(|e| context("get parent of", e.into()))?;
    }
    Err(io::Error::other("device tree root not reached within 64 levels").into())
}

fn read_policy(node: u32) -> Result<(), FixtureError> {
    let property = |key, label| -> io::Result<u32> {
        let (mut value, mut len, mut kind) = (0u32, 4u32, 0u32);
        config(
            // SAFETY: value holds four bytes. The size and type outputs are live,
            // and the configuration manager does not retain the supplied pointers.
            unsafe {
                CM_Get_DevNode_Registry_PropertyW(
                    node,
                    key,
                    &mut kind,
                    (&mut value as *mut u32).cast(),
                    &mut len,
                    0,
                )
            },
            label,
        )?;
        if kind != 4 || len != 4 {
            return Err(io::Error::other(format!(
                "invalid DWORD for {label}, type={kind}, bytes={len}"
            )));
        }
        Ok(value)
    };
    // CM_DRP_REMOVAL_POLICY, CM_DRP_REMOVAL_POLICY_HW_DEFAULT and CM_DRP_CAPABILITIES.
    validate_policy(
        property(32, "removal policy")?,
        property(33, "hardware removal default")?,
        property(16, "capabilities")?,
    )
}

fn validate_policy(policy: u32, default: u32, capabilities: u32) -> Result<(), FixtureError> {
    // ExpectNoRemoval is the only accepted policy. Reject overrides as
    // well as ejectable, removable or dock devices even on fixed media.
    if policy != 1 || default != 1 || capabilities & (2 | 4 | 8) != 0 {
        let reason = format!(
            "unsafe removal policy={policy}, hardware default={default}, capabilities={capabilities} (expected 1, 1, no eject/removable/dock flags)"
        );
        if !(1..=3).contains(&policy) || !(1..=3).contains(&default) {
            return Err(io::Error::other(reason).into());
        }
        return Err(FixtureError::VolumePolicy(reason));
    }
    Ok(())
}

#[test]
fn only_explicit_storage_policies_count_as_refusals() {
    assert!(check_drive_type(3).is_ok());
    assert!(check_hotplug([8, 0x0100_0000]).is_ok());
    for rejected in [
        check_drive_type(2),
        check_hotplug([8, 1]),
        check_hotplug([8, 1 << 8]),
        check_hotplug([8, 1 << 16]),
        check_chain(1, 1, |_| validate_policy(2, 2, 98), |_| unreachable!()),
    ] {
        assert!(
            rejected
                .unwrap_err()
                .at("open", std::path::Path::new("fixture"))
                .is_policy_refusal()
        );
    }
    for (code, reason) in [
        (0, "DRIVE_UNKNOWN"),
        (1, "DRIVE_NO_ROOT_DIR"),
        (7, "unexpected drive type"),
    ] {
        let error = check_drive_type(code).unwrap_err();
        assert!(!error.is_policy_refusal());
        let message = error.to_string();
        assert!(
            message.contains(&format!("GetDriveTypeW returned {code}: {reason}")),
            "{message}"
        );
    }
    for failed in [
        check_hotplug([4, 1]),
        validate_policy(0, 1, 0),
        check_chain(
            1,
            1,
            |_| Err(io::Error::other("query failed").into()),
            |_| unreachable!(),
        ),
    ] {
        assert!(!failed.unwrap_err().is_policy_refusal());
    }
}

#[test]
fn benchmark_rejects_iscsi_and_unverified_transports() {
    for bus in [0, 1, 6, 7, 9, 14, 15, 16, u32::MAX] {
        assert!(check_bus(bus).unwrap_err().is_policy_refusal());
    }
    for bus in [3, 11, 17] {
        check_bus(bus).unwrap();
    }
}

#[test]
fn enumeration_failure_reports_target_and_configret() {
    let message = interface_list_result(8, 26).unwrap_err().to_string();
    assert!(message.contains("disk 8"), "{message}");
    assert!(message.contains("CONFIGRET 26"), "{message}");
    assert!(interface_list_result(8, 0).is_ok());
}

#[test]
fn matched_disk_keeps_number_and_policy_error() {
    let name = [66u16, 0];
    let lookup = |err: FixtureError| {
        find_disk(
            [name.as_slice()].into_iter(),
            8,
            |_| Ok(Some((8, ()))),
            |_, _| Err(err),
        )
        .unwrap_err()
    };
    let e = lookup(config(26, "get disk instance ID").unwrap_err().into());
    let message = e.to_string();
    assert!(message.contains("disk 8"), "{message}");
    assert!(message.contains("B"), "{message}");
    assert_eq!(
        std::error::Error::source(&e).unwrap().to_string(),
        "get disk instance ID: CONFIGRET 26"
    );
    assert!(!e.is_policy_refusal());
    let e = lookup(validate_policy(2, 2, 98).unwrap_err());
    assert!(e.to_string().contains("disk 8"), "{e}");
    assert!(e.is_policy_refusal());
}

#[test]
fn missing_unrelated_device_does_not_veto_the_target() {
    let absent = [65u16, 0];
    let fixed = [66u16, 0];
    let candidates = [absent.as_slice(), fixed.as_slice()];
    let identify = |path: &std::path::Path| {
        if path == std::path::Path::new("A") {
            return Err(io::Error::other("detached A").into());
        }
        Ok(Some((7, ())))
    };
    assert!(
        find_disk(candidates.into_iter(), 7, identify, |name, _| {
            assert_eq!(name, fixed);
            Ok(())
        })
        .is_ok()
    );
    let e = find_disk(candidates.into_iter(), 8, identify, |_, _| unreachable!()).unwrap_err();
    let message = e.to_string();
    assert!(message.contains("disk 8"), "{message}");
    assert!(message.contains("detached A"), "{message}");
    assert_eq!(
        std::error::Error::source(&e).unwrap().to_string(),
        "detached A"
    );
    let e = find_disk(
        [fixed.as_slice()].into_iter(),
        8,
        identify,
        |_, _| unreachable!(),
    )
    .unwrap_err();
    assert!(e.to_string().contains("disk 8"), "{e}");
    assert!(
        find_disk(candidates.into_iter(), 7, identify, |_, _| validate_policy(
            2, 1, 0
        ))
        .is_err()
    );
}

#[test]
fn guid_lookup_preserves_the_windows_error() {
    use std::error::Error;
    // The NUL device has a valid handle but no volume GUID.
    let path = Path::new("NUL");
    let error = require_fixed_volume(&File::open(path).unwrap(), path).unwrap_err();
    assert!(
        error.to_string().contains("resolve volume GUID NUL"),
        "{error}"
    );
    let mut cause = &error as &dyn Error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    let code = cause.downcast_ref::<io::Error>().unwrap().raw_os_error();
    assert!(matches!(code, Some(n) if n != 0));
}

#[test]
fn ancestor_failure_keeps_node_depth_and_original_error() {
    use std::error::Error;
    for parent_query in [true, false] {
        let failed = check_chain(
            3,
            1,
            |node| {
                if node == 2 && !parent_query {
                    return Err(io::Error::from_raw_os_error(5).into());
                }
                Ok(())
            },
            |node| {
                if node == 2 && parent_query {
                    return Err(io::Error::from_raw_os_error(5));
                }
                Ok(node - 1)
            },
        )
        .unwrap_err();
        let message = failed.to_string();
        assert!(
            message.contains("node 2") && message.contains("depth 1"),
            "{message}"
        );
        assert!(!failed.is_policy_refusal());
        let mut cause = failed.source();
        while let Some(error) = cause {
            if error.is::<io::Error>() {
                break;
            }
            cause = error.source();
        }
        assert_eq!(
            cause
                .and_then(|e| e.downcast_ref::<io::Error>())
                .and_then(io::Error::raw_os_error),
            Some(5)
        );
    }
}

#[test]
fn a_fixed_child_needs_a_stable_path_to_the_root() {
    let parent = |n| Ok(n - 1);
    assert!(check_chain(2, 0, |_| Ok(()), parent).is_ok());
    let err = check_chain(
        2,
        0,
        |n| validate_policy(if n == 1 { 3 } else { 1 }, 1, 0),
        parent,
    )
    .unwrap_err();
    assert!(err.to_string().contains("policy=3"));
    assert!(err.is_policy_refusal());
    let parent_error = check_chain(
        2,
        0,
        |_| Ok(()),
        |node| {
            if node == 1 {
                config(26, "get parent device")?;
            }
            Ok(node - 1)
        },
    )
    .unwrap_err();
    let message = parent_error.to_string();
    assert!(
        message.contains("node 1 at depth 1") && message.contains("CONFIGRET 26"),
        "{message}"
    );
    assert!(check_chain(2, 0, |_| Ok(()), |_| Err(io::Error::other("gone"))).is_err());
    assert!(check_chain(2, 0, |_| Ok(()), Ok).is_err());
}

#[test]
fn requires_non_removable_policy_and_hardware() {
    assert!(validate_policy(1, 1, 96).is_ok());
    for policy in [0, 2, 3, 4] {
        assert!(validate_policy(policy, 1, 96).is_err());
        assert!(validate_policy(1, policy, 96).is_err());
    }
    for flag in [2, 4, 8] {
        assert!(validate_policy(1, 1, flag).is_err());
    }
    for (policy, default, capabilities, expected) in [
        (2, 1, 0, "policy=2"),
        (1, 3, 0, "hardware default=3"),
        (1, 1, 4, "capabilities=4"),
    ] {
        let message = validate_policy(policy, default, capabilities)
            .unwrap_err()
            .to_string();
        assert!(message.contains(expected), "{message}");
    }
}
