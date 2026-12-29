//! Exercise the actual POSIX probe with a synthetic sysfs tree. None of these
//! tests needs a storage controller, hardware identifiers, sudo or debugfs.
use super::*;
use std::{fs, path::Path};

const SIZE: usize = 1_332_264;
const FIRST: usize = 37_928;
const STRIDE: usize = 2_528;

fn fixture_map() -> Vec<u8> {
    let mut data = vec![0; SIZE];
    data[..4].copy_from_slice(&(SIZE as u32).to_le_bytes());
    data[32..34].copy_from_slice(&3u16.to_le_bytes());
    data[4136..5160].fill(0xff);
    // Deliberately not in lsblk, channel or SCSI target order.
    for (i, (target, level, width, depth)) in [(1u16, 5, 4, 1), (129, 1, 2, 2), (0, 1, 2, 1)]
        .into_iter()
        .enumerate()
    {
        let idx = 4136 + 2 * usize::from(target);
        data[idx..idx + 2].copy_from_slice(&(i as u16).to_le_bytes());
        let ld = FIRST + i * STRIDE;
        data[ld + 8..ld + 16].copy_from_slice(&8_000_000u64.to_le_bytes());
        data[ld + 16] = depth;
        data[ld + 17] = level;
        data[ld + 19] = width;
        data[ld + 20] = if level == 5 { width - 1 } else { 1 };
        data[ld + 22] = level;
        data[ld + 24..ld + 26].copy_from_slice(&target.to_le_bytes());
        for span in 0..usize::from(depth) {
            data[ld + 186 + 296 * span] = width;
        }
    }
    data
}

fn read_map(map: &[u8]) -> Vec<String> {
    let file = tempfile::NamedTempFile::new().unwrap();
    fs::write(file.path(), map).unwrap();
    let script = concat!(
        "timeout() { shift 3; \"$@\"; }\n",
        include_str!("host_megaraid.sh"),
        "\nrift_megaraid_map \"$1\" 7"
    );
    let result = Command::new("/bin/sh")
        .args(["-c", script, "rift"])
        .arg(file.path())
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    let mut lines = String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    lines.sort();
    lines
}

#[test]
fn validates_the_whole_map_before_emitting_any_volume() {
    let mut b = fixture_map();
    assert!(read_map(&b[..SIZE - 1]).is_empty());
    b.push(0);
    assert!(read_map(&b).is_empty());
    b.pop();
    b[0] ^= 1;
    assert!(read_map(&b).is_empty());
    b[..4].copy_from_slice(&665_896u32.to_le_bytes());
    assert_eq!(
        read_map(&b),
        ["map 7 0 raid1 2", "map 7 1 raid5 4", "map 7 129 raid10 4"]
    );
    // An inconsistent index on the *last* LD invalidates the snapshot.
    b[4136] = 0;
    assert!(read_map(&b).is_empty());
    b[4136] = 2;
    b[FIRST + 2 * STRIDE + 16] = 9;
    assert!(read_map(&b).is_empty());
}

#[test]
fn tries_a_second_system_cli_without_retrying_aliases_or_expanding_the_command() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("storcli");
    let second = dir.path().join("perccli");
    use std::os::unix::fs::PermissionsExt;
    fs::write(&first, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&first, fs::Permissions::from_mode(0o700)).unwrap();
    fs::hard_link(&first, dir.path().join("alias")).unwrap();
    fs::copy(&first, &second).unwrap();
    let source = include_str!("host_raid.sh");
    let start = source.find("for cli in ").unwrap();
    let end = source[start..].find("; do").unwrap() + start;
    let cli = format!(
        "{}for cli in \"$dir/storcli\" \"$dir/alias\" \"$dir/perccli\"{}",
        &source[..start],
        &source[end..]
    );
    let script = format!(
        r#"
timeout() {{
   [ "$1 $2 $3" = "-k 1 2" ] && [ "$5 $6 $7" = "/call show nolog" ] && [ "$#" = 7 ] || return 1
   case "$4" in
       */storcli) echo 'permission denied';;
       */perccli) echo '0/0 RAID6 Optl RW secret-label';;
   esac
}}
{cli}
rift_raid_info
"#
    );
    let run = || {
        let result = Command::new("/bin/sh")
            .env("dir", dir.path())
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stdout).unwrap()
    };
    assert_eq!(run(), "array raid6 0\n");
    fs::remove_file(second).unwrap();
    assert_eq!(run(), "raid-query denied\n");
}

#[test]
fn handles_uneven_spans_and_ignores_unknown_levels() {
    let mut b = fixture_map();
    b[FIRST + 17] = 6;
    b[FIRST + 16] = 2;
    b[FIRST + 19] = 0;
    b[FIRST + 186 + 296] = 6;
    b[FIRST + STRIDE + 17] = 5;
    b[FIRST + STRIDE + 186] = 3;
    b[FIRST + STRIDE + 186 + 296] = 5;
    b[FIRST + 2 * STRIDE + 17] = 0xff;
    assert_eq!(read_map(&b), ["map 7 1 raid60 10", "map 7 129 raid50 8"]);
}

const FIXTURE: &str = r#"
uname() { echo Linux; }
udevadm() { :; }
lscpu() { echo '0,0'; }
lspci() { :; }
timeout() {
    case "$4" in
        od) shift 3; "$@"
            if [ "$change" = 1 ];then echo 5 > "$tree/class/scsi_host/host4/raid_map_id";fi ;;
    esac
}
findmnt() { echo /dev/sda1; }
lsblk() {
    case "$1" in -s*) echo 'sda disk 479559942144 0 MR9560-8i';return;; esac
    cat <<'DRIVES'
sdb disk 17999671066624 1 MR9560-8i
sdc disk 7679401525248 0 MR9560-8i
sda disk 479559942144 0 MR9560-8i
sda1 part 477000000000 0
sdd disk 1000000000000 0 Data
sde disk 2000000000000 1 Volume
DRIVES
}
"#;

fn probe(tree: &Path, change: bool) -> HostHardware {
    let code = SCRIPT
        .replace("/sys/", "\"$tree\"/")
        .replace("/proc/", "\"$tree\"/proc/")
        .replace(
            include_str!("host_raid.sh"),
            "rift_raid_info() { echo 'raid-query missing'; }",
        );
    let mut shell = Command::new("/bin/sh");
    shell
        .env("tree", tree)
        .env("change", if change { "1" } else { "0" })
        .args(["-c", &format!("{FIXTURE}\n{code}"), "rift", "login"]);
    identify(shell, true).unwrap().hardware
}

#[test]
fn binds_by_host_channel_and_id_and_counts_root_only_once() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path();
    let host = tree.join("class/scsi_host/host4");
    let dump = tree.join("kernel/debug/megaraid_sas/scsi_host4/raidmap_dump");
    fs::create_dir_all(&host).unwrap();
    fs::create_dir_all(dump.parent().unwrap()).unwrap();
    fs::write(&dump, fixture_map()).unwrap();
    fs::write(host.join("proc_name"), "megaraid_sas\n").unwrap();
    fs::write(host.join("raid_map_id"), "4\n").unwrap();
    for (address, name) in [
        ("4:2:0:0", "sda"),
        ("4:2:1:0", "sdb"),
        ("4:3:1:0", "sdc"),
        ("4:0:1:0", "sdd"),
        ("5:2:0:0", "sde"),
    ] {
        fs::create_dir_all(tree.join(format!("class/scsi_disk/{address}/device/block/{name}")))
            .unwrap();
    }
    let other = tree.join("class/scsi_disk/5:2:0:0/device/raid_devices/5:2:0:0");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("level"), "raid6\n").unwrap();
    let d = probe(tree, false).drives;
    assert_eq!(d.total_bytes(), 29_158_632_534_016);
    assert_eq!(d.logical_bytes, 28_158_632_534_016);
    assert_eq!((d.count(), d.ssd), (1, 1));
    assert_eq!(d.raid_query, None);
    assert!(d.raid_controller && d.devices[0].system);
    let layouts = d
        .devices
        .iter()
        .map(|dev| dev.array.as_ref().map(|a| (a.level.as_str(), a.members)))
        .collect::<Vec<_>>();
    assert_eq!(
        layouts,
        [
            Some(("RAID 1", 2)),
            Some(("RAID 5", 4)),
            Some(("RAID 10", 4)),
            None,
            Some(("RAID 6", 0))
        ]
    );
    // Concurrent change: reject these three LDs, keep independent sysfs data.
    for changed in [true, false] {
        if !changed {
            fs::remove_file(&dump).unwrap();
        }
        let d = probe(tree, changed).drives;
        assert_eq!(d.total_bytes(), 29_158_632_534_016);
        assert_eq!(d.raid_query, Some(RaidQuery::Missing));
        assert!(
            d.devices[..3]
                .iter()
                .all(|d| d.kind == DriveKind::Logical && d.array.is_none())
        );
        assert_eq!(d.devices[3].kind, DriveKind::Ssd);
        assert_eq!(d.devices[4].array.as_ref().unwrap().level, "RAID 6");
    }
}
