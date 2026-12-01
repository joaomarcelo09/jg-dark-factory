//! Container setup, run in the `df-sandbox-setup` helper: a fresh, single-threaded process, so
//! forking is safe.
//!
//! Stage 1 (the helper): parent-death signal, join the lab cgroup, pin every bind source with an
//! `O_PATH` fd and its dev/inode, create the user namespace (identity map of the caller's uid and
//! gid), then the mount, pid, net, ipc and uts namespaces, and fork.
//!
//! Stage 2 (pid 1 of the new pid namespace): build the root on a tmpfs, **binding by path inside
//! the new mount namespace** and checking that each mounted target has the pinned dev/inode
//! (pitfall 2: binding through a descriptor opened in another mount namespace fails with EINVAL),
//! mount `/proc`, `/dev`, `/tmp`, bring up loopback, `pivot_root`, set the hostname, and exec the
//! init. Capabilities end with that exec: the init and every agent run as the user's own uid.

use std::ffi::CString;
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sched::{CloneFlags, unshare};
use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, fork};

use crate::config::{Bind, ContainerConfig};

/// A bind source pinned before the namespaces are created.
struct Pinned {
    bind: Bind,
    _fd: OwnedFd,
    dev: u64,
    ino: u64,
    is_dir: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    #[error("{step}: {source}")]
    Sys { step: String, source: io::Error },
    #[error(
        "mount identity check failed for {target}: expected dev/inode {expected:?}, found {found:?}"
    )]
    Identity {
        target: String,
        expected: (u64, u64),
        found: (u64, u64),
    },
}

fn sys<T>(step: impl Into<String>, r: Result<T, impl Into<io::Error>>) -> Result<T, SetupError> {
    r.map_err(|e| SetupError::Sys {
        step: step.into(),
        source: e.into(),
    })
}

fn nixerr(e: nix::Error) -> io::Error {
    io::Error::from_raw_os_error(e as i32)
}

fn pin(bind: &Bind) -> Result<Pinned, SetupError> {
    let c = CString::new(bind.source.as_os_str().as_bytes()).expect("path without NUL");
    // SAFETY: c is a valid C string; O_PATH opens without reading.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(SetupError::Sys {
            step: format!("pin bind source {}", bind.source.display()),
            source: io::Error::last_os_error(),
        });
    }
    // SAFETY: fd was just returned by open and is owned here.
    let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid fd and out pointer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(SetupError::Sys {
            step: format!("fstat {}", bind.source.display()),
            source: io::Error::last_os_error(),
        });
    }
    Ok(Pinned {
        bind: bind.clone(),
        _fd: fd,
        dev: st.st_dev,
        ino: st.st_ino,
        is_dir: st.st_mode & libc::S_IFMT == libc::S_IFDIR,
    })
}

fn write_file(path: &str, data: &str) -> Result<(), SetupError> {
    sys(
        format!("write {path}"),
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|mut f| f.write_all(data.as_bytes())),
    )
}

/// Mount flags that are locked on a mount inherited into a user namespace and must be kept
/// when remounting read-only, or the kernel answers EPERM.
fn locked_flags(path: &Path) -> MsFlags {
    let mut flags = MsFlags::empty();
    if let Ok(st) = nix::sys::statvfs::statvfs(path) {
        use nix::sys::statvfs::FsFlags;
        let f = st.flags();
        if f.contains(FsFlags::ST_NOSUID) {
            flags |= MsFlags::MS_NOSUID;
        }
        if f.contains(FsFlags::ST_NODEV) {
            flags |= MsFlags::MS_NODEV;
        }
        if f.contains(FsFlags::ST_NOEXEC) {
            flags |= MsFlags::MS_NOEXEC;
        }
        if f.contains(FsFlags::ST_NOATIME) {
            flags |= MsFlags::MS_NOATIME;
        }
        if f.contains(FsFlags::ST_NODIRATIME) {
            flags |= MsFlags::MS_NODIRATIME;
        }
        if f.contains(FsFlags::ST_RELATIME) {
            flags |= MsFlags::MS_RELATIME;
        }
    }
    flags
}

fn under(root: &Path, inside: &Path) -> PathBuf {
    root.join(inside.strip_prefix("/").unwrap_or(inside))
}

/// Follows symlinks in the last component of `path` (a path under `root`) the way they resolve
/// **inside** the container: an absolute link target is taken relative to `root`, and `..` never
/// climbs above it. Setup runs before `pivot_root`, so letting the kernel follow such a link (for
/// example `/etc/resolv.conf -> /run/systemd/resolve/stub-resolv.conf`) would reach the host's file:
/// the mount would land outside the container, or fail when the host has no such file.
pub(crate) fn resolve_in_root(root: &Path, path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    for _ in 0..16 {
        let Ok(link) = fs::read_link(&cur) else {
            return cur;
        };
        let base = if link.is_absolute() {
            PathBuf::from("/")
        } else {
            let parent = cur.parent().unwrap_or(root);
            Path::new("/").join(parent.strip_prefix(root).unwrap_or(Path::new("")))
        };
        let mut inside = PathBuf::from("/");
        for c in base.join(&link).components() {
            match c {
                std::path::Component::ParentDir => {
                    inside.pop();
                }
                std::path::Component::Normal(n) => inside.push(n),
                _ => {}
            }
        }
        cur = under(root, &inside);
    }
    cur
}

/// Binds one pinned source by path, inside the current (new) mount namespace, and checks that the
/// target now has the pinned identity.
fn bind_pinned(root: &Path, p: &Pinned) -> Result<(), SetupError> {
    let target = resolve_in_root(root, &under(root, &p.bind.target));
    if p.is_dir {
        sys(
            format!("mkdir {}", target.display()),
            fs::create_dir_all(&target),
        )?;
    } else {
        if let Some(parent) = target.parent() {
            sys(
                format!("mkdir {}", parent.display()),
                fs::create_dir_all(parent),
            )?;
        }
        if !target.exists() {
            sys(
                format!("create {}", target.display()),
                fs::File::create(&target).map(|_| ()),
            )?;
        }
    }
    sys(
        format!(
            "bind {} -> {}",
            p.bind.source.display(),
            p.bind.target.display()
        ),
        mount(
            Some(&p.bind.source),
            &target,
            None::<&str>,
            MsFlags::MS_BIND | MsFlags::MS_REC,
            None::<&str>,
        )
        .map_err(nixerr),
    )?;
    if p.bind.read_only {
        let flags =
            MsFlags::MS_BIND | MsFlags::MS_REMOUNT | MsFlags::MS_RDONLY | locked_flags(&target);
        sys(
            format!("remount read-only {}", p.bind.target.display()),
            mount(None::<&str>, &target, None::<&str>, flags, None::<&str>).map_err(nixerr),
        )?;
    }
    let md = sys(format!("stat {}", target.display()), fs::metadata(&target))?;
    if (md.dev(), md.ino()) != (p.dev, p.ino) {
        return Err(SetupError::Identity {
            target: p.bind.target.display().to_string(),
            expected: (p.dev, p.ino),
            found: (md.dev(), md.ino()),
        });
    }
    Ok(())
}

fn loopback_up() -> Result<(), SetupError> {
    // SAFETY: plain socket/ioctl calls with a zeroed, correctly sized ifreq.
    unsafe {
        let s = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(SetupError::Sys {
                step: "socket for loopback".into(),
                source: io::Error::last_os_error(),
            });
        }
        let mut ifr: libc::ifreq = std::mem::zeroed();
        for (i, b) in b"lo\0".iter().enumerate() {
            ifr.ifr_name[i] = *b as libc::c_char;
        }
        if libc::ioctl(s, libc::SIOCGIFFLAGS, &mut ifr) < 0 {
            let e = io::Error::last_os_error();
            libc::close(s);
            return Err(SetupError::Sys {
                step: "get loopback flags".into(),
                source: e,
            });
        }
        ifr.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        if libc::ioctl(s, libc::SIOCSIFFLAGS, &ifr) < 0 {
            let e = io::Error::last_os_error();
            libc::close(s);
            return Err(SetupError::Sys {
                step: "bring loopback up".into(),
                source: e,
            });
        }
        libc::close(s);
    }
    Ok(())
}

fn mount_fs(
    fstype: &str,
    target: &Path,
    flags: MsFlags,
    data: Option<&str>,
) -> Result<(), SetupError> {
    sys(
        format!("mkdir {}", target.display()),
        fs::create_dir_all(target),
    )?;
    sys(
        format!("mount {fstype} on {}", target.display()),
        mount(Some(fstype), target, Some(fstype), flags, data).map_err(nixerr),
    )
}

/// Stage 2: runs as pid 1 of the new pid namespace.
fn build_root_and_exec(
    cfg: &ContainerConfig,
    pinned: &[Pinned],
) -> Result<std::convert::Infallible, SetupError> {
    sys(
        "make mounts private",
        mount(
            None::<&str>,
            "/",
            None::<&str>,
            MsFlags::MS_REC | MsFlags::MS_PRIVATE,
            None::<&str>,
        )
        .map_err(nixerr),
    )?;
    let root = cfg.run_dir.join("rootfs");
    sys(
        format!("mkdir {}", root.display()),
        fs::create_dir_all(&root),
    )?;
    mount_fs(
        "tmpfs",
        &root,
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("mode=0755,size=64m"),
    )?;

    // Host symlinks such as /bin -> usr/bin are recreated as they are.
    for d in ["bin", "lib", "lib64", "sbin"] {
        let host = Path::new("/").join(d);
        if let Ok(target) = fs::read_link(&host) {
            sys(
                format!("symlink /{d}"),
                std::os::unix::fs::symlink(target, root.join(d)),
            )?;
        }
    }
    for p in pinned {
        bind_pinned(&root, p)?;
    }
    let nosuid_nodev = MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
    mount_fs(
        "proc",
        &root.join("proc"),
        nosuid_nodev | MsFlags::MS_NOEXEC,
        None,
    )?;
    mount_fs(
        "tmpfs",
        &root.join("dev"),
        MsFlags::MS_NOSUID,
        Some("mode=0755,size=1m"),
    )?;
    for dev in ["null", "zero", "full", "random", "urandom", "tty"] {
        let host = Path::new("/dev").join(dev);
        let p = pin(&Bind::rw(&host, Path::new("/dev").join(dev)))?;
        bind_pinned(&root, &p)?;
    }
    for (link, target) in [
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        sys(
            format!("symlink /dev/{link}"),
            std::os::unix::fs::symlink(target, root.join("dev").join(link)),
        )?;
    }
    if mount_fs(
        "devpts",
        &root.join("dev/pts"),
        MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC,
        Some("newinstance,ptmxmode=0666,mode=0620"),
    )
    .is_ok()
    {
        let _ = std::os::unix::fs::symlink("pts/ptmx", root.join("dev/ptmx"));
    }
    mount_fs(
        "tmpfs",
        &root.join("dev/shm"),
        nosuid_nodev,
        Some("mode=1777,size=256m"),
    )?;
    mount_fs(
        "tmpfs",
        &root.join("tmp"),
        nosuid_nodev,
        Some("mode=1777,size=2g"),
    )?;
    // An empty /home: nothing of the user's home is visible.
    mount_fs(
        "tmpfs",
        &root.join("home"),
        nosuid_nodev,
        Some("mode=0755,size=1m"),
    )?;

    // pivot_root into the new root.
    sys("chdir new root", std::env::set_current_dir(&root))?;
    sys("mkdir .oldroot", fs::create_dir_all(root.join(".oldroot")))?;
    sys(
        "pivot_root",
        nix::unistd::pivot_root(".", ".oldroot").map_err(nixerr),
    )?;
    sys("chdir /", std::env::set_current_dir("/"))?;
    sys(
        "detach old root",
        umount2("/.oldroot", MntFlags::MNT_DETACH).map_err(nixerr),
    )?;
    let _ = fs::remove_dir("/.oldroot");

    sys(
        "sethostname",
        nix::unistd::sethostname(&cfg.hostname).map_err(nixerr),
    )?;
    loopback_up()?;

    let argv: Vec<CString> = cfg
        .init_argv
        .iter()
        .map(|a| CString::new(a.as_str()).expect("argv without NUL"))
        .collect();
    let envp: Vec<CString> = cfg
        .init_env
        .iter()
        .map(|(k, v)| CString::new(format!("{k}={v}")).expect("env without NUL"))
        .collect();
    sys("chdir /lab", std::env::set_current_dir("/lab"))?;
    Err(SetupError::Sys {
        step: format!(
            "exec {}",
            cfg.init_argv.first().map(String::as_str).unwrap_or("?")
        ),
        source: nixerr(nix::unistd::execve(&argv[0], &argv, &envp).unwrap_err()),
    })
}

/// The whole setup. Returns the exit code for the helper.
/// Prints `INIT_PID <host pid>` on stdout once pid 1 is forked.
pub fn run(cfg: &ContainerConfig) -> i32 {
    match run_inner(cfg) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("df-sandbox-setup: {e}");
            125
        }
    }
}

/// Binds in mount order: a bind inside another one's target (`/lab/specs` in `/lab`) is mounted
/// after it, so the outer bind does not cover it. Otherwise the given order is kept.
fn mount_order(mut binds: Vec<Bind>) -> Vec<Bind> {
    binds.sort_by_key(|b| b.target.components().count());
    binds
}

fn run_inner(cfg: &ContainerConfig) -> Result<i32, SetupError> {
    // SAFETY: prctl with integer arguments.
    sys(
        "parent-death signal",
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        },
    )?;
    if let Some(cg) = &cfg.cgroup {
        sys(
            format!("join cgroup {}", cg.display()),
            fs::write(cg.join("cgroup.procs"), std::process::id().to_string()),
        )?;
    }
    let mut binds: Vec<Bind> = cfg.binds.clone();
    binds.push(Bind::rw(&cfg.lab_root, "/lab"));
    binds.push(Bind::rw(&cfg.socket_dir, "/run/df"));
    let pinned = mount_order(binds)
        .iter()
        .map(pin)
        .collect::<Result<Vec<_>, _>>()?;

    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    sys(
        "create user namespace",
        unshare(CloneFlags::CLONE_NEWUSER).map_err(nixerr),
    )?;
    write_file("/proc/self/setgroups", "deny")?;
    write_file("/proc/self/uid_map", &format!("{uid} {uid} 1\n"))?;
    write_file("/proc/self/gid_map", &format!("{gid} {gid} 1\n"))?;
    sys(
        "create mount, pid, net, ipc and uts namespaces",
        unshare(
            CloneFlags::CLONE_NEWNS
                | CloneFlags::CLONE_NEWPID
                | CloneFlags::CLONE_NEWNET
                | CloneFlags::CLONE_NEWIPC
                | CloneFlags::CLONE_NEWUTS,
        )
        .map_err(nixerr),
    )?;
    // SAFETY: this helper is single-threaded (it is a fresh process that started no threads).
    match unsafe { fork() }.map_err(nixerr) {
        Err(e) => Err(SetupError::Sys {
            step: "fork pid 1".into(),
            source: e,
        }),
        Ok(ForkResult::Child) => {
            // SAFETY: prctl with integer arguments.
            unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
            match build_root_and_exec(cfg, &pinned) {
                Ok(never) => match never {},
                Err(e) => {
                    eprintln!("df-sandbox-setup: {e}");
                    // SAFETY: immediate exit of the forked child.
                    unsafe { libc::_exit(126) }
                }
            }
        }
        Ok(ForkResult::Parent { child }) => {
            println!("INIT_PID {}", child.as_raw());
            let _ = io::stdout().flush();
            Ok(wait_init(child))
        }
    }
}

/// Waits for pid 1, forwarding SIGTERM and SIGINT to it.
fn wait_init(child: Pid) -> i32 {
    static CHILD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    CHILD.store(child.as_raw(), std::sync::atomic::Ordering::SeqCst);
    extern "C" fn forward(sig: libc::c_int) {
        let pid = CHILD.load(std::sync::atomic::Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: kill is async-signal-safe.
            unsafe { libc::kill(pid, sig) };
        }
    }
    // SAFETY: installing a handler that only calls an async-signal-safe function.
    unsafe {
        libc::signal(libc::SIGTERM, forward as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, forward as *const () as libc::sighandler_t);
    }
    loop {
        match waitpid(child, None) {
            Ok(WaitStatus::Exited(_, code)) => return code,
            Ok(WaitStatus::Signaled(_, sig, _)) => return 128 + sig as i32,
            Ok(_) => continue,
            Err(nix::Error::EINTR) => continue,
            Err(_) => return 125,
        }
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::resolve_in_root;
    use std::os::unix::fs::symlink;

    #[test]
    fn symlinks_resolve_inside_the_root() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        std::fs::create_dir_all(root.join("etc")).unwrap();
        // Absolute (Arch) and relative (Ubuntu) forms of the systemd-resolved link.
        symlink(
            "/run/systemd/resolve/stub-resolv.conf",
            root.join("etc/abs"),
        )
        .unwrap();
        symlink(
            "../run/systemd/resolve/stub-resolv.conf",
            root.join("etc/rel"),
        )
        .unwrap();
        symlink("../../../../escape", root.join("etc/up")).unwrap();
        let want = root.join("run/systemd/resolve/stub-resolv.conf");
        assert_eq!(resolve_in_root(root, &root.join("etc/abs")), want);
        assert_eq!(resolve_in_root(root, &root.join("etc/rel")), want);
        assert_eq!(
            resolve_in_root(root, &root.join("etc/up")),
            root.join("escape")
        );
        assert_eq!(
            resolve_in_root(root, &root.join("etc/plain")),
            root.join("etc/plain")
        );
    }
}

#[cfg(test)]
mod mount_order_tests {
    use super::mount_order;
    use crate::config::Bind;

    #[test]
    fn nested_binds_mount_after_their_parent() {
        let binds = vec![
            Bind::ro("/state/specs", "/lab/specs"),
            Bind::ro("/usr", "/usr"),
            Bind::ro("/etc/hosts.lab", "/etc/hosts"),
            Bind::ro("/etc", "/etc"),
            Bind::rw("/state/root", "/lab"),
        ];
        let order: Vec<String> = mount_order(binds)
            .iter()
            .map(|b| b.target.display().to_string())
            .collect();
        let at = |t: &str| order.iter().position(|o| o == t).unwrap();
        assert!(at("/lab") < at("/lab/specs"), "{order:?}");
        assert!(at("/etc") < at("/etc/hosts"), "{order:?}");
    }
}
