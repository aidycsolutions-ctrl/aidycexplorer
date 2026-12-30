//! Discos que GVfs no enseña: lo que está en /mnt y lo que /etc/fstab deja sin montar.
//!
//! /proc/self/mounts y /etc/fstab tienen el mismo formato: origen, carpeta y tipo.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const MOUNTS: &str = "/proc/self/mounts";

/// Aquí se enseña cualquier disco, también los de red.
const FOR_DISKS: [&str; 3] = ["/mnt", "/media", "/run/media"];
/// Aquí nunca: son partes del sistema aunque estén en otra partición.
const FOR_SYSTEM: [&str; 13] = [
    "/boot", "/efi", "/etc", "/home", "/nix", "/ostree", "/root", "/run", "/snap", "/sysroot",
    "/tmp", "/usr", "/var",
];
const VIRTUAL: [&str; 10] = [
    "cgroup2",
    "devpts",
    "devtmpfs",
    "efivarfs",
    "mqueue",
    "proc",
    "securityfs",
    "swap",
    "sysfs",
    "tmpfs",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Disk {
    pub device: PathBuf,
    pub path: PathBuf,
}

fn table(text: &[u8]) -> Vec<(Disk, String)> {
    text.split(|byte| *byte == b'\n')
        .filter(|line| !line.trim_ascii_start().starts_with(b"#"))
        .filter_map(|line| {
            let mut fields = line
                .split(|byte| byte.is_ascii_whitespace())
                .filter(|field| !field.is_empty());
            let disk = Disk {
                device: unescape(fields.next()?),
                path: unescape(fields.next()?),
            };
            Some((disk, String::from_utf8_lossy(fields.next()?).into_owned()))
        })
        .collect()
}

/// Los espacios y otros caracteres vienen en octal: «\040».
fn unescape(field: &[u8]) -> PathBuf {
    let mut bytes = Vec::new();
    let mut rest = field;
    while let Some((&byte, tail)) = rest.split_first() {
        let octal = tail
            .get(..3)
            .filter(|_| byte == b'\\')
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        bytes.push(octal.unwrap_or(byte));
        rest = if octal.is_some() { &tail[3..] } else { tail };
    }
    OsString::from_vec(bytes).into()
}

fn is_under(path: &Path, bases: &[&str]) -> bool {
    bases.iter().any(|base| path.starts_with(base))
}

/// Los discos montados que interesan de la tabla de montajes.
pub fn mounted(mounts: &[u8]) -> Vec<Disk> {
    let table = table(mounts);
    let system = table
        .iter()
        .rfind(|(disk, _)| disk.path == Path::new("/"))
        .map(|(disk, _)| disk.device.clone());
    let mut disks: Vec<Disk> = Vec::new();
    for (disk, kind) in table {
        // Fuera de las carpetas para discos solo cuentan los de verdad, y no los
        // subvolúmenes del propio sistema.
        let wanted = is_under(&disk.path, &FOR_DISKS)
            || (disk.device.starts_with("/dev")
                && Some(&disk.device) != system.as_ref()
                && disk.path != Path::new("/")
                && !is_under(&disk.path, &FOR_SYSTEM));
        if wanted && !VIRTUAL.contains(&kind.as_str()) {
            // Si hay dos en la misma carpeta, se ve el último.
            disks.retain(|known| known.path != disk.path);
            disks.push(disk);
        }
    }
    disks
}

/// Los de /etc/fstab que están conectados pero sin montar.
pub fn pending(fstab: &[u8], mounts: &[u8], exists: impl Fn(&Path) -> bool) -> Vec<Disk> {
    let mounted = table(mounts);
    table(fstab)
        .into_iter()
        .filter(|(disk, kind)| {
            disk.path.is_absolute()
                && disk.path != Path::new("/")
                && (is_under(&disk.path, &FOR_DISKS) || !is_under(&disk.path, &FOR_SYSTEM))
                && !VIRTUAL.contains(&kind.as_str())
                && !mounted.iter().any(|(known, _)| known.path == disk.path)
        })
        .map(|(disk, _)| Disk {
            device: device_path(&disk.device),
            path: disk.path,
        })
        // Los de red («servidor:/carpeta») no tienen archivo que comprobar.
        .filter(|disk| !disk.device.starts_with("/dev") || exists(&disk.device))
        .collect()
}

/// «UUID=…» como archivo de /dev.
fn device_path(device: &Path) -> PathBuf {
    let text = device.as_os_str().as_bytes();
    for (tag, folder) in [
        ("UUID=", "by-uuid"),
        ("LABEL=", "by-label"),
        ("PARTUUID=", "by-partuuid"),
        ("PARTLABEL=", "by-partlabel"),
    ] {
        if let Some(value) = text.strip_prefix(tag.as_bytes()) {
            let value: Vec<u8> = value.iter().copied().filter(|byte| *byte != b'"').collect();
            return Path::new("/dev/disk")
                .join(folder)
                .join(OsString::from_vec(value));
        }
    }
    device.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTED: &[u8] = b"\
/dev/nvme0n1p2 / btrfs rw 0 0
/dev/nvme0n1p2 /.snapshots btrfs rw 0 0
/dev/nvme0n1p1 /efi vfat rw 0 0
tmpfs /run/media tmpfs rw 0 0
/dev/sda1 /mnt/Mis\\040Juegos ext4 rw 0 0
nas:/fotos /mnt/nas nfs4 rw 0 0
proc /mnt/raiz/proc proc rw 0 0
/dev/sdb1 /datos ext4 rw 0 0
/dev/loop0 /snap/core squashfs ro 0 0
";

    fn paths(disks: &[Disk]) -> Vec<&str> {
        disks
            .iter()
            .map(|disk| disk.path.to_str().unwrap())
            .collect()
    }

    #[test]
    fn shows_disks_and_hides_the_system() {
        let disks = mounted(MOUNTED);
        assert_eq!(paths(&disks), ["/mnt/Mis Juegos", "/mnt/nas", "/datos"]);
        assert_eq!(disks[0].device, Path::new("/dev/sda1"));
    }

    #[test]
    fn offers_what_fstab_leaves_unmounted() {
        let fstab = b"\
# UUID=0 /mnt/comentario ext4 defaults 0 0
UUID=1 / btrfs defaults 0 0
UUID=2 none swap defaults 0 0
LABEL=\"Juegos\" /mnt/Mis\\040Juegos ext4 noauto 0 0
UUID=3\t/mnt/copias\text4\tnoauto 0 0
UUID=4 /mnt/desconectado ext4 nofail 0 0
nas:/peli /mnt/peli nfs noauto 0 0
tmpfs /tmp tmpfs defaults 0 0
";
        let found = pending(fstab, MOUNTED, |device| {
            device != Path::new("/dev/disk/by-uuid/4")
        });
        assert_eq!(paths(&found), ["/mnt/copias", "/mnt/peli"]);
        assert_eq!(found[0].device, Path::new("/dev/disk/by-uuid/3"));
    }
}
