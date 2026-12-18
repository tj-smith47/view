//! `writer::open_private_log` against real files.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use view_proc::writer::open_private_log;

#[test]
fn a_log_left_open_to_others_is_closed_on_open() -> std::io::Result<()> {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("private-log-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("old.log");
    std::fs::write(&path, "kept\n")?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    open_private_log(std::fs::OpenOptions::new().append(true), &path)?;
    let mode = std::fs::metadata(&path)?.permissions().mode();
    let kept = std::fs::read_to_string(&path)?;
    std::fs::remove_dir_all(&dir)?;
    assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    assert_eq!(kept, "kept\n");
    Ok(())
}

#[test]
fn a_device_keeps_its_mode() -> std::io::Result<()> {
    let devnull = Path::new("/dev/null");
    let before = std::fs::metadata(devnull)?.permissions().mode();
    open_private_log(std::fs::OpenOptions::new().append(true), devnull)?;
    assert_eq!(std::fs::metadata(devnull)?.permissions().mode(), before);
    Ok(())
}
