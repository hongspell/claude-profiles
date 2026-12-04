//! 系统调用的安全封装。整个工程里 `unsafe` 只允许出现在这个模块（连同 `ffi/` 下的子模块）和 `ui` 模块。
//! 所有函数在系统调用失败时返回 `None` / `Err`，不 panic。

use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// 当前所有进程的 pid。
pub fn all_pids() -> Vec<i32> {
    // 先问数量，再多留一些余量取列表。
    let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if n <= 0 {
        return Vec::new();
    }
    let cap = n as usize + 64;
    let mut buf = vec![0i32; cap];
    let bytes = (cap * std::mem::size_of::<i32>()) as libc::c_int;
    let got = unsafe { libc::proc_listallpids(buf.as_mut_ptr().cast(), bytes) };
    if got <= 0 {
        return Vec::new();
    }
    buf.truncate(got as usize);
    buf
}

/// 进程可执行文件的路径。
pub fn pid_path(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    Some(PathBuf::from(OsString::from_vec(buf)))
}

/// 进程的命令行参数（`KERN_PROCARGS2`）。只能读同一用户的进程。
pub fn pid_args(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 || size < 5 {
        return None;
    }
    let mut buf = vec![0u8; size];
    let r = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 || size < 5 {
        return None;
    }
    buf.truncate(size);
    parse_procargs2(&buf)
}

/// 布局：i32 argc，可执行路径，若干 NUL 填充，然后是 argc 个以 NUL 结尾的参数。
fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?);
    if argc < 0 {
        return None;
    }
    let mut rest = &buf[4..];
    let end = rest.iter().position(|&b| b == 0)?;
    rest = &rest[end..];
    let start = rest.iter().position(|&b| b != 0)?;
    rest = &rest[start..];
    let mut out = Vec::with_capacity(argc as usize);
    for part in rest.split(|&b| b == 0).take(argc as usize) {
        out.push(String::from_utf8_lossy(part).into_owned());
    }
    Some(out)
}

/// 进程的基本信息（`PROC_PIDTBSDINFO`）。只能读同一用户的进程。
fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n != size {
        return None;
    }
    Some(unsafe { info.assume_init() })
}

/// 进程启动时刻（自 1970 起的微秒）。
pub fn pid_start_micros(pid: i32) -> Option<u64> {
    let info = bsd_info(pid)?;
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// 进程的父进程和它所在的进程组。
pub fn pid_parent_and_group(pid: i32) -> Option<(i32, i32)> {
    let info = bsd_info(pid)?;
    Some((info.pbi_ppid as i32, info.pbi_pgid as i32))
}

/// 进程是否还在（发信号 0）。
pub fn pid_alive(pid: i32) -> bool {
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// kqueue 报上来的进程事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcEvent {
    /// 被盯的父进程 fork 了。macOS 的 `NOTE_FORK` 不带子进程 pid，要自己比对进程表。
    Fork,
    /// 某个被跟踪的子进程换了可执行文件（这时路径和参数才是最终的）。
    Exec(i32),
    /// 某个被跟踪的子进程退出了。
    Exit(i32),
}

/// 盯一个父进程的 fork，并可以跟踪子进程的 exec / exit。
pub struct ProcWatch {
    kq: libc::c_int,
    parent: i32,
}

impl ProcWatch {
    pub fn new(parent: i32) -> io::Result<Self> {
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            return Err(io::Error::last_os_error());
        }
        let watch = Self { kq, parent };
        watch.register(parent, libc::NOTE_FORK)?;
        Ok(watch)
    }

    /// 跟踪一个子进程的 exec 和 exit。进程已经不在时返回 `Err`（ESRCH）。
    pub fn track(&self, pid: i32) -> io::Result<()> {
        // 被盯的父进程自己不能再登记：一个 kqueue 里同一个进程只有一份登记，
        // 后登记的会把“盯它的 fork”整个换掉，之后就再也收不到 fork 事件了。
        if pid == self.parent {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        self.register(pid, libc::NOTE_EXEC | libc::NOTE_EXIT)
    }

    fn register(&self, pid: i32, fflags: u32) -> io::Result<()> {
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let r = unsafe {
            libc::kevent(
                self.kq,
                &change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// 等一次事件。超时返回 `Ok(None)`。
    pub fn wait(&self, timeout_ms: u64) -> io::Result<Option<ProcEvent>> {
        let ts = libc::timespec {
            tv_sec: (timeout_ms / 1000) as libc::time_t,
            tv_nsec: ((timeout_ms % 1000) * 1_000_000) as libc::c_long,
        };
        let mut ev = std::mem::MaybeUninit::<libc::kevent>::zeroed();
        loop {
            let n = unsafe { libc::kevent(self.kq, std::ptr::null(), 0, ev.as_mut_ptr(), 1, &ts) };
            if n == 0 {
                return Ok(None);
            }
            if n > 0 {
                let ev = unsafe { ev.assume_init() };
                let pid = ev.ident as i32;
                return Ok(Some(
                    if pid == self.parent && ev.fflags & libc::NOTE_FORK != 0 {
                        ProcEvent::Fork
                    } else if ev.fflags & libc::NOTE_EXIT != 0 {
                        ProcEvent::Exit(pid)
                    } else {
                        ProcEvent::Exec(pid)
                    },
                ));
            }
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return Err(e);
            }
        }
    }
}

impl Drop for ProcWatch {
    fn drop(&mut self) {
        unsafe { libc::close(self.kq) };
    }
}

/// 当前用户的 uid。launchd 里“这个用户的图形会话”这个域要用它来指名。
pub fn user_id() -> u32 {
    unsafe { libc::getuid() }
}

/// 当前进程的父进程。父进程退出之后这里变成 1（launchd 接手）。
// 只有界面程序（`claude-profiles-ui`）用到。
#[allow(dead_code)]
pub fn parent_pid() -> i32 {
    unsafe { libc::getppid() }
}

/// 系统的大版本号（比如 15、26）。问不到是 `None`。
// 只有界面程序（`claude-profiles-ui`）用到。
#[allow(dead_code)]
pub fn os_major() -> Option<u32> {
    let mut buf = [0u8; 32];
    let mut len = buf.len();
    let r = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if r != 0 {
        return None;
    }
    let text = std::str::from_utf8(buf.get(..len)?).ok()?;
    text.trim_end_matches('\0').split('.').next()?.parse().ok()
}

/// 让当前进程脱离启动它的那个会话和进程组，之后不受那边的终端或进程组信号影响。
/// 当前进程是进程组长时会失败（EPERM）。
pub fn new_session() -> io::Result<()> {
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// 请一个进程退出（SIGTERM）。
pub fn terminate(pid: i32) -> io::Result<()> {
    signal(pid, libc::SIGTERM)
}

/// 强行结束一个进程（SIGKILL）。
pub fn kill_now(pid: i32) -> io::Result<()> {
    signal(pid, libc::SIGKILL)
}

fn signal(pid: i32, sig: libc::c_int) -> io::Result<()> {
    // kill(2) 对 0 和负数另有含义（整个进程组、所有进程），pid 1 是 launchd：一律不发。
    if pid <= 1 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    if unsafe { libc::kill(pid, sig) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Kqueue(libc::c_int);

impl Kqueue {
    fn new() -> io::Result<Self> {
        let kq = unsafe { libc::kqueue() };
        if kq < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(kq))
    }
}

impl Drop for Kqueue {
    fn drop(&mut self) {
        unsafe { libc::close(self.0) };
    }
}

/// 等一个进程退出。事件驱动，不轮询。返回 `true` 表示它已经不在了，`false` 表示等到了超时。
/// `timeout_ms` 为 `None` 时一直等。只能等同一用户的进程，不要求是自己的子进程。
pub fn wait_for_exit(pid: i32, timeout_ms: Option<u64>) -> io::Result<bool> {
    if pid <= 0 {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let kq = Kqueue::new()?;
    let change = libc::kevent {
        ident: pid as libc::uintptr_t,
        filter: libc::EVFILT_PROC,
        flags: libc::EV_ADD,
        fflags: libc::NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let r = unsafe { libc::kevent(kq.0, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
    if r != 0 {
        let e = io::Error::last_os_error();
        // 注册的时候它就已经不在了。
        return if e.raw_os_error() == Some(libc::ESRCH) {
            Ok(true)
        } else {
            Err(e)
        };
    }
    let ts = timeout_ms.map(|ms| libc::timespec {
        tv_sec: (ms / 1000) as libc::time_t,
        tv_nsec: ((ms % 1000) * 1_000_000) as libc::c_long,
    });
    let ts_ptr = ts
        .as_ref()
        .map_or(std::ptr::null(), |t| t as *const libc::timespec);
    let mut ev = std::mem::MaybeUninit::<libc::kevent>::zeroed();
    loop {
        let n = unsafe { libc::kevent(kq.0, std::ptr::null(), 0, ev.as_mut_ptr(), 1, ts_ptr) };
        if n > 0 {
            return Ok(true);
        }
        if n == 0 {
            return Ok(false);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

/// 等一组进程里随便哪一个退出，返回退出的那一个；等到超时是 `None`。事件驱动，不轮询。
/// 登记的时候就已经不在了的，直接算它退出。
pub fn wait_for_any_exit(pids: &[i32], timeout_ms: Option<u64>) -> io::Result<Option<i32>> {
    if pids.is_empty() || pids.iter().any(|&pid| pid <= 0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let kq = Kqueue::new()?;
    for &pid in pids {
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let r =
            unsafe { libc::kevent(kq.0, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if r != 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(libc::ESRCH) {
                Ok(Some(pid))
            } else {
                Err(e)
            };
        }
    }
    let ts = timeout_ms.map(|ms| libc::timespec {
        tv_sec: (ms / 1000) as libc::time_t,
        tv_nsec: ((ms % 1000) * 1_000_000) as libc::c_long,
    });
    let ts_ptr = ts
        .as_ref()
        .map_or(std::ptr::null(), |t| t as *const libc::timespec);
    let mut ev = std::mem::MaybeUninit::<libc::kevent>::zeroed();
    loop {
        let n = unsafe { libc::kevent(kq.0, std::ptr::null(), 0, ev.as_mut_ptr(), 1, ts_ptr) };
        if n > 0 {
            let ev = unsafe { ev.assume_init() };
            return Ok(Some(ev.ident as i32));
        }
        if n == 0 {
            return Ok(None);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

/// `sys/proc_info.h` 的 `struct proc_fileinfo`。libc crate 没有收它。
#[repr(C)]
struct ProcFileInfo {
    fi_openflags: u32,
    fi_status: u32,
    fi_offset: i64,
    fi_type: i32,
    fi_guardflags: u32,
}

/// `sys/proc_info.h` 的 `struct vnode_fdinfowithpath`。
#[repr(C)]
struct VnodeFdInfoWithPath {
    pfi: ProcFileInfo,
    pvip: libc::vnode_info_path,
}

/// `sys/proc_info.h` 的 `PROC_PIDFDVNODEPATHINFO`。
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;

/// 一个进程此刻打开着的文件和目录的路径（系统给的是解析过符号链接的真实路径）。
/// 只能看同一用户的进程。用来代替 `lsof`，后者会卡几十秒。
pub fn open_file_paths(pid: i32) -> Option<Vec<PathBuf>> {
    let entry = std::mem::size_of::<libc::proc_fdinfo>();
    let need =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
    if need <= 0 {
        return None;
    }
    // 多留一些：两次调用之间它可能又打开了新文件。
    let cap = need as usize / entry + 64;
    let mut fds = vec![unsafe { std::mem::zeroed::<libc::proc_fdinfo>() }; cap];
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            (cap * entry) as libc::c_int,
        )
    };
    if got <= 0 {
        return None;
    }
    fds.truncate(got as usize / entry);

    let size = std::mem::size_of::<VnodeFdInfoWithPath>();
    let mut paths = Vec::new();
    for fd in fds {
        if fd.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
            continue;
        }
        let mut info = std::mem::MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd.proc_fd,
                PROC_PIDFDVNODEPATHINFO,
                info.as_mut_ptr().cast(),
                size as libc::c_int,
            )
        };
        // 两次调用之间这个描述符可能已经关了；大小对不上说明结构体布局和系统不一致，也跳过。
        if n as usize != size {
            continue;
        }
        let info = unsafe { info.assume_init() };
        let bytes: Vec<u8> = info
            .pvip
            .vip_path
            .iter()
            .flatten()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        if !bytes.is_empty() {
            paths.push(PathBuf::from(OsString::from_vec(bytes)));
        }
    }
    Some(paths)
}

/// 现在的本地时间，`2026-12-03 08:25:57` 的形式，写日志用。
pub fn local_time() -> String {
    local_time_at(unsafe { libc::time(std::ptr::null_mut()) })
}

/// 把一个时刻（自 1970 起的秒）写成本地时间。
pub fn local_time_at(when: i64) -> String {
    let now: libc::time_t = when;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    if unsafe { libc::localtime_r(&now, tm.as_mut_ptr()) }.is_null() {
        return now.to_string();
    }
    let tm = unsafe { tm.assume_init() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_of_another_process_is_noticed() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.2")
            .spawn()
            .expect("起不了 sleep");
        let pid = child.id() as i32;
        assert!(matches!(wait_for_exit(pid, Some(20)), Ok(false)));
        assert!(matches!(wait_for_exit(pid, Some(5000)), Ok(true)));
        child.wait().expect("收不回 sleep");
        // 已经不在的进程：马上返回。
        assert!(matches!(wait_for_exit(pid, None), Ok(true)));
    }

    #[test]
    fn the_first_of_several_processes_to_exit_is_reported() {
        let spawn = |secs: &str| {
            std::process::Command::new("/bin/sleep")
                .arg(secs)
                .spawn()
                .expect("起不了 sleep")
        };
        let mut slow = spawn("5");
        let mut quick = spawn("0.2");
        let pids = [slow.id() as i32, quick.id() as i32];
        assert!(matches!(wait_for_any_exit(&pids, Some(20)), Ok(None)));
        let first = wait_for_any_exit(&pids, Some(5000)).expect("等事件出错");
        assert_eq!(first, Some(quick.id() as i32));
        quick.wait().expect("收不回 sleep");
        // 其中一个早就不在了：马上报它，不用等。
        let again = wait_for_any_exit(&pids, None).expect("等事件出错");
        assert_eq!(again, Some(quick.id() as i32));
        slow.kill().expect("结束不了 sleep");
        slow.wait().expect("收不回 sleep");
        assert!(wait_for_any_exit(&[], Some(1)).is_err());
        assert!(wait_for_any_exit(&[0], Some(1)).is_err());
    }

    #[test]
    fn the_watched_parent_cannot_be_tracked_over_its_fork_watch() {
        let me = std::process::id() as i32;
        let watch = ProcWatch::new(me).expect("建不了 kqueue");
        assert!(watch.track(me).is_err());
        // 盯 fork 的那份登记还在：自己起一个子进程，收得到 fork 事件。
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("0.3")
            .spawn()
            .expect("起不了 sleep");
        assert_eq!(watch.wait(2000).expect("等事件出错"), Some(ProcEvent::Fork));
        // 跟踪这个子进程：它退出时收得到。
        watch.track(child.id() as i32).expect("跟踪子进程");
        assert_eq!(
            watch.wait(5000).expect("等事件出错"),
            Some(ProcEvent::Exit(child.id() as i32))
        );
        child.wait().expect("收不回 sleep");
    }

    #[test]
    fn open_files_of_own_process_are_listed() {
        let dir = crate::testdir::TestDir::new("ffi-open-files");
        let held = dir.path().join("held-open");
        let _file = std::fs::File::create(&held).expect("建不了文件");
        let paths = open_file_paths(std::process::id() as i32).expect("列不出自己打开的文件");
        assert!(paths.contains(&held), "{paths:?} 里没有 {held:?}");
    }

    #[test]
    fn dangerous_signal_targets_are_refused() {
        for pid in [-1, 0, 1] {
            assert!(terminate(pid).is_err());
            assert!(kill_now(pid).is_err());
        }
    }

    #[test]
    fn the_os_version_and_our_parent_are_known() {
        let major = os_major().expect("问得到系统版本");
        assert!((11..200).contains(&major), "{major}");
        assert!(parent_pid() > 0);
    }

    #[test]
    fn local_time_has_the_expected_shape() {
        let text = local_time();
        assert_eq!(text.len(), 19, "{text}");
        assert_eq!(&text[4..5], "-");
        assert_eq!(&text[10..11], " ");
        // 一天之内的两个时刻，写出来只差在时分秒上的可能性之外，至少形状一样、内容不同。
        let earlier = local_time_at(1_700_000_000);
        assert_eq!(earlier.len(), 19, "{earlier}");
        assert!(earlier.starts_with("2023-11-"), "{earlier}");
    }

    #[test]
    fn a_child_knows_its_parent_and_group() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .expect("起不了 sleep");
        let me = std::process::id() as i32;
        let (parent, group) = pid_parent_and_group(child.id() as i32).expect("读不到子进程的信息");
        assert_eq!(parent, me);
        // 没有另立进程组的子进程和我们同组。
        let (_, mine) = pid_parent_and_group(me).expect("读不到自己的信息");
        assert_eq!(group, mine);
        let _ = child.kill();
        child.wait().expect("收不回 sleep");
    }

    #[test]
    fn procargs2_layout() {
        let mut b = 2i32.to_ne_bytes().to_vec();
        b.extend_from_slice(b"/bin/x\0\0\0\0x\0--user-data-dir=/a b\0ENV=1\0");
        assert_eq!(
            parse_procargs2(&b),
            Some(vec!["x".to_string(), "--user-data-dir=/a b".to_string()])
        );
    }

    #[test]
    fn own_process_is_visible() {
        let me = std::process::id() as i32;
        assert!(pid_alive(me));
        assert!(pid_path(me).is_some());
        assert!(pid_args(me).is_some_and(|a| !a.is_empty()));
        assert!(pid_start_micros(me).is_some());
    }
}
