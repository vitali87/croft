//! Which process is at the other end of a local TCP connection.

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// How long a server may take to accept a connection the kernel has already
/// completed for it. Until then no process holds the other end.
const ACCEPT_WINDOW: Duration = Duration::from_secs(3);

/// Whether a process of the group `pgid` holds the other end of `stream`.
///
/// A port says nothing about who listens on it: a local process can take it
/// before the intended server binds it, or after that server let it go. This
/// asks the system about this one connection, after it was made, so a swapped
/// listener cannot pass. False when the system does not tell.
pub fn group_holds_other_end(pgid: u32, stream: &TcpStream) -> bool {
    let (Ok(theirs), Ok(ours)) = (stream.peer_addr(), stream.local_addr()) else {
        return false;
    };
    let deadline = Instant::now() + ACCEPT_WINDOW;
    loop {
        match other_end(pgid, theirs, ours) {
            End::Group => return true,
            End::Stranger => return false,
            End::NobodyYet if Instant::now() >= deadline => return false,
            End::NobodyYet => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// Who holds the other end of a connection right now.
#[derive(Debug, PartialEq, Eq)]
enum End {
    Group,
    /// Only Linux can tell this from [`End::NobodyYet`].
    #[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
    Stranger,
    NobodyYet,
}

/// The socket's inode comes from the kernel's connection tables, and its
/// holder from the open files of the group's processes.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn other_end(pgid: u32, theirs: SocketAddr, ours: SocketAddr) -> End {
    let inode = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .find_map(|table| connection_inode(&table, theirs, ours));
    // Inode 0: the connection still waits in the listener's queue.
    let Some(inode) = inode.filter(|inode| *inode != 0) else {
        return End::NobodyYet;
    };
    let socket = format!("socket:[{inode}]");
    let holds = |pid: i32| {
        std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
            fds.flatten().any(|fd| {
                std::fs::read_link(fd.path()).is_ok_and(|to| to.as_os_str() == socket.as_str())
            })
        })
    };
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return End::Stranger;
    };
    let held = processes
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        // SAFETY: getpgid only reads the process table.
        .filter(|pid| unsafe { libc::getpgid(*pid) } == pgid.cast_signed())
        .any(holds);
    if held { End::Group } else { End::Stranger }
}

/// The inode of the socket at `local` connected to `remote`, from the text of
/// a `/proc/net/tcp` or `/proc/net/tcp6` table.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn connection_inode(table: &str, local: SocketAddr, remote: SocketAddr) -> Option<u64> {
    let forms = [
        (table_address(local, false), table_address(remote, false)),
        (table_address(local, true), table_address(remote, true)),
    ];
    table.lines().skip(1).find_map(|row| {
        let fields: Vec<&str> = row.split_whitespace().collect();
        let (from, to) = (fields.get(1)?, fields.get(2)?);
        forms
            .iter()
            .any(|(local, remote)| local == from && remote == to)
            .then(|| fields.get(9)?.parse().ok())?
    })
}

/// `address` as those tables print it: each 32-bit word of the IP in the
/// machine's byte order, then the port, all in hex. `mapped` gives an IPv4
/// address the IPv6 form a dual-stack server's socket has.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn table_address(address: SocketAddr, mapped: bool) -> String {
    use std::fmt::Write;
    let octets = match address.ip() {
        std::net::IpAddr::V4(ip) if mapped => ip.to_ipv6_mapped().octets().to_vec(),
        std::net::IpAddr::V4(ip) => ip.octets().to_vec(),
        std::net::IpAddr::V6(ip) => ip.octets().to_vec(),
    };
    let mut out = String::new();
    for word in octets.as_chunks::<4>().0 {
        let _ = write!(out, "{:08X}", u32::from_ne_bytes(*word));
    }
    let _ = write!(out, ":{:04X}", address.port());
    out
}

/// `lsof` lists the group's connections. `-b -w` keep it off the file
/// systems, which a TCP row needs nothing of.
#[cfg(target_os = "macos")]
fn other_end(pgid: u32, theirs: SocketAddr, ours: SocketAddr) -> End {
    let mut lsof = std::process::Command::new("/usr/sbin/lsof");
    lsof.args(["-b", "-w", "-nP", "-a", "-g"])
        .arg(pgid.to_string())
        .arg(format!("-iTCP:{}", theirs.port()))
        .arg("-Fn")
        .stdin(std::process::Stdio::null());
    let row = format!("n{theirs}->{ours}");
    let listed = lsof.output().is_ok_and(|out| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|l| l == row)
    });
    if listed { End::Group } else { End::NobodyYet }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn other_end(_pgid: u32, _theirs: SocketAddr, _ours: SocketAddr) -> End {
    End::NobodyYet
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::unix::process::CommandExt;

    /// Set for the copy of this test program that plays the server.
    const SERVE: &str = "CROFT_TEST_PEER_SERVER";

    /// Not a test of its own: the server
    /// [`only_the_group_that_accepted_the_connection_holds_its_other_end`]
    /// starts. It prints its port, accepts one connection and waits.
    #[test]
    fn a_server_for_the_test_below() {
        if std::env::var_os(SERVE).is_none() {
            return;
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // The test harness prints without a newline first.
        println!("\nport {}", listener.local_addr().unwrap().port());
        let _held = listener.accept().unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn only_the_group_that_accepted_the_connection_holds_its_other_end() {
        use std::io::BufRead;
        let mut server = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "proc::peer::tests::a_server_for_the_test_below",
                "--nocapture",
            ])
            .env(SERVE, "1")
            .stdout(std::process::Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let port: u16 = std::io::BufReader::new(server.stdout.take().unwrap())
            .lines()
            .find_map(|line| line.unwrap().strip_prefix("port ")?.parse().ok())
            .unwrap();
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let holds = group_holds_other_end(server.id(), &stream);
        server.kill().unwrap();
        server.wait().unwrap();
        assert!(holds);

        // A listener of this process, asked about under another group.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _held = listener.accept().unwrap();
        assert!(!group_holds_other_end(server.id(), &stream));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_connection_is_found_by_both_of_its_addresses() {
        let end = |s: &str| s.parse::<SocketAddr>().unwrap();
        let (theirs, ours) = (end("127.0.0.1:4711"), end("127.0.0.1:50000"));
        let row = |local: SocketAddr, remote: SocketAddr, mapped, inode| {
            format!(
                "   0: {} {} 01 00000000:00000000 00:00000000 00000000  1000        0 {inode} 1",
                table_address(local, mapped),
                table_address(remote, mapped)
            )
        };
        let table = |rows: &[String]| format!("header\n{}\n", rows.join("\n"));
        let ours_too = row(ours, theirs, false, 7);
        assert_eq!(
            connection_inode(
                &table(&[ours_too.clone(), row(theirs, ours, false, 9)]),
                theirs,
                ours
            ),
            Some(9)
        );
        assert_eq!(
            connection_inode(&table(&[row(theirs, ours, true, 11)]), theirs, ours),
            Some(11)
        );
        assert_eq!(connection_inode(&table(&[ours_too]), theirs, ours), None);
    }
}
