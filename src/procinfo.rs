use crate::policy::Stdin;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum CwdState {
    Present(PathBuf),
    Deleted,
    Unknown,
}

#[cfg(target_os = "macos")]
pub fn cwd_state(pid: u32) -> CwdState {
    use std::ffi::OsStr;
    use std::io::ErrorKind;
    use std::mem::{size_of, MaybeUninit};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;

    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return CwdState::Unknown;
    };
    let mut buffer = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo receives a writable, aligned buffer of the size and
    // type required for PROC_PIDVNODEPATHINFO. All its fields are integers;
    // the buffer starts zeroed, and we only read it after a full-size result.
    let info = unsafe {
        let written = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            buffer.as_mut_ptr().cast(),
            size,
        );
        if written != size {
            return CwdState::Unknown;
        }
        buffer.assume_init()
    };
    let path_bytes: Vec<_> = info
        .pvi_cdir
        .vip_path
        .into_iter()
        .flatten()
        .take_while(|&byte| byte != 0)
        .map(|byte| byte as u8)
        .collect();
    let path = Path::new(OsStr::from_bytes(&path_bytes));
    if !path.is_absolute() {
        return CwdState::Unknown;
    }

    let stat = info.pvi_cdir.vip_vi.vi_stat;
    match std::fs::metadata(path) {
        Ok(metadata)
            if metadata.ino() == stat.vst_ino && metadata.dev() == u64::from(stat.vst_dev) =>
        {
            CwdState::Present(path.to_owned())
        }
        Ok(_) => CwdState::Deleted,
        Err(err)
            if err.kind() == ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir) =>
        {
            CwdState::Deleted
        }
        Err(_) => CwdState::Unknown,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn cwd_state(_pid: u32) -> CwdState {
    CwdState::Unknown
}

pub fn in_git_checkout(dir: &Path) -> bool {
    dir.ancestors().any(|parent| {
        std::fs::metadata(parent.join(".git"))
            .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir())
    })
}

#[cfg(target_os = "macos")]
pub fn stdin_state(pid: u32) -> Stdin {
    let Ok(output) = std::process::Command::new("/usr/sbin/lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "0", "-F", "tn"])
        .output()
    else {
        return Stdin::Unknown;
    };
    if !output.status.success() {
        return Stdin::Unknown;
    }
    std::str::from_utf8(&output.stdout)
        .map(parse_lsof_stdin)
        .unwrap_or(Stdin::Unknown)
}

#[cfg(not(target_os = "macos"))]
pub fn stdin_state(_pid: u32) -> Stdin {
    Stdin::Unknown
}

#[cfg(any(target_os = "macos", test))]
fn parse_lsof_stdin(out: &str) -> Stdin {
    let mut fields = out
        .lines()
        .skip_while(|line| *line != "f0")
        .skip(1)
        .take_while(|line| !line.starts_with(['f', 'p']));
    let kind = fields.clone().find_map(|line| line.strip_prefix('t'));
    match kind {
        Some(kind @ ("PIPE" | "unix")) => {
            let name = fields.find_map(|line| line.strip_prefix('n'));
            match (kind, name) {
                // lsof prints "->(none)" for a closed peer. A never-connected
                // socket looks the same, but nothing hands one to a child as
                // stdin: all 73 live MCP sockets here show "->0x…".
                ("PIPE", Some("")) | ("unix", Some("->(none)")) => Stdin::Orphaned,
                (_, Some(name))
                    if name.strip_prefix("->0x").is_some_and(|peer| {
                        !peer.is_empty() && peer.bytes().all(|byte| byte.is_ascii_hexdigit())
                    }) =>
                {
                    Stdin::Connected
                }
                // A Unix socket path says nothing about its peer.
                _ => Stdin::Unknown,
            }
        }
        Some(_) => Stdin::Other,
        None => Stdin::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_lsof_stdin() {
        for (out, expected) in [
            ("p1\nf0\ntPIPE\nn\n", Stdin::Orphaned),
            ("p1\nf0\ntunix\nn->0x5faf\n", Stdin::Connected),
            ("p1\nf0\ntunix\nn/tmp/probe.sock\n", Stdin::Unknown),
            ("p1\nf0\ntunix\nn->(none)\n", Stdin::Orphaned),
            ("p1\nf0\ntunix\nn\n", Stdin::Unknown),
            ("p1\nf0\ntunix\nn/tmp/probe->0x5faf\n", Stdin::Unknown),
            ("p1\nf0\ntPIPE\nn->0xb380\n", Stdin::Connected),
            ("p1\nf0\ntPIPE\nnunexpected\n", Stdin::Unknown),
            ("p1\nf0\ntCHR\nn/dev/null\n", Stdin::Other),
            ("p1\nf0\ntPIPE\n", Stdin::Unknown),
            ("", Stdin::Unknown),
        ] {
            assert_eq!(parse_lsof_stdin(out), expected, "{out:?}");
        }
    }

    #[cfg(target_os = "macos")]
    mod macos {
        use super::*;
        use std::{
            fs,
            path::Path,
            process::{Child, Command, Stdio},
        };

        fn probe(base: &Path, dir: &Path, stdin: Stdio) -> Child {
            let executable = base.join("pj-procinfo-sleep");
            if !executable.exists() {
                std::os::unix::fs::symlink("/bin/sleep", &executable).expect("link probe binary");
            }
            Command::new(executable)
                .arg("30")
                .current_dir(dir)
                .stdin(stdin)
                .spawn()
                .expect("spawn probe")
        }

        fn reap(child: &mut Child) {
            let _ = child.kill();
            child.wait().expect("wait for probe");
        }

        #[test]
        fn test_cwd_state_tracks_deletion() {
            let tmp = tempfile::tempdir().expect("sandbox");
            let dir = tmp.path().canonicalize().expect("absolute cwd").join("d");
            fs::create_dir(&dir).expect("create cwd");
            let mut child = probe(tmp.path(), &dir, Stdio::null());
            let present = cwd_state(child.id());
            let removed = fs::remove_dir(&dir);
            let deleted = cwd_state(child.id());
            let recreated = fs::create_dir(&dir);
            let replaced = cwd_state(child.id());
            reap(&mut child);
            removed.expect("remove cwd");
            recreated.expect("recreate cwd");
            assert_eq!(present, CwdState::Present(dir));
            assert_eq!(deleted, CwdState::Deleted);
            assert_eq!(replaced, CwdState::Deleted);
        }

        #[test]
        fn test_cwd_state_parent_missing_is_unknown() {
            let tmp = tempfile::tempdir().expect("sandbox");
            let parent = tmp.path().join("a");
            let dir = parent.join("b");
            fs::create_dir_all(&dir).expect("create cwd");
            let mut child = probe(tmp.path(), &dir, Stdio::null());
            let removed = fs::remove_dir_all(&parent);
            let state = cwd_state(child.id());
            reap(&mut child);
            removed.expect("remove cwd and parent");
            assert_eq!(state, CwdState::Unknown);
        }

        #[test]
        fn test_cwd_state_dead_pid_is_unknown() {
            let tmp = tempfile::tempdir().expect("sandbox");
            let mut child = probe(tmp.path(), tmp.path(), Stdio::null());
            let pid = child.id();
            reap(&mut child);
            assert_eq!(cwd_state(u32::MAX), CwdState::Unknown);
            assert_eq!(cwd_state(pid), CwdState::Unknown);
        }

        #[test]
        fn test_stdin_state_live() {
            let tmp = tempfile::tempdir().expect("sandbox");
            let mut piped = probe(tmp.path(), tmp.path(), Stdio::piped());
            let connected = stdin_state(piped.id());
            drop(piped.stdin.take());
            let orphaned = stdin_state(piped.id());
            reap(&mut piped);
            let dead = stdin_state(piped.id());
            let mut null = probe(tmp.path(), tmp.path(), Stdio::null());
            let other = stdin_state(null.id());
            reap(&mut null);
            assert_eq!(connected, Stdin::Connected);
            assert_eq!(orphaned, Stdin::Orphaned);
            assert_eq!(other, Stdin::Other);
            assert_eq!(dead, Stdin::Unknown);
        }
    }

    #[test]
    fn test_in_git_checkout() {
        // The configured TMPDIR may itself be inside a Git checkout.
        let tmp = tempfile::tempdir_in("/tmp").expect("sandbox");
        let repo = tmp.path().join("repo");
        let sub = repo.join("sub");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(&sub).expect("create worktree");
        std::fs::create_dir(&other).expect("create unrelated directory");
        std::fs::write(repo.join(".git"), "gitdir: /somewhere").expect("write git marker");
        assert!(in_git_checkout(&sub));
        assert!(!in_git_checkout(&other));
        std::fs::remove_file(repo.join(".git")).expect("remove gitfile");
        std::fs::create_dir(repo.join(".git")).expect("create git directory");
        assert!(in_git_checkout(&sub));
    }
}
