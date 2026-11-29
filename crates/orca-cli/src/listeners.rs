//! The TCP ports this PC listens on, with the process behind each (Detect, LOCAL-ENGINES.md):
//! read-only, loopback and all-interfaces IPv4/IPv6 only. Engines whose app picks its own port
//! (Comfy Desktop, LM Studio's alternatives) are found this way, not by a fixed list.
//!
//! - Windows: `GetExtendedTcpTable` (listeners with their PID), the image name and the command
//!   line of each PID (`QueryFullProcessImageNameW`, `NtQueryInformationProcess`).
//! - Linux: `/proc/net/tcp{,6}` (LISTEN sockets by inode) and `/proc/<pid>/fd` for the owner.
//! - macOS: `lsof -nP -iTCP -sTCP:LISTEN` and `ps`.
//!
//! Nothing is started, stopped or written; a process this user can't read has no name.

use std::collections::BTreeMap;

/// One listening port and the process behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    pub port: u16,
    pub pid: u32,
    /// The executable's file name (`python3.12.exe`, `ollama`), empty when unreadable.
    pub name: String,
    /// Its command line (empty when unreadable).
    pub cmdline: String,
}

/// Every port listening on loopback or all interfaces, one entry per port (the first owner).
pub fn listening() -> Vec<Listener> {
    let mut by_port: BTreeMap<u16, Listener> = BTreeMap::new();
    for l in imp::listening() {
        by_port.entry(l.port).or_insert(l);
    }
    by_port.into_values().collect()
}

/// An app a process is known to be, from its name and command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct App {
    /// Shown next to the engine: `Comfy Desktop`, `LM Studio`.
    pub label: &'static str,
    /// A stable piece of the name or command line to find it again by.
    pub needle: &'static str,
}

/// Known engine apps, most specific first: `needle` is matched (lowercase) against the process
/// name and command line.
pub const KNOWN: &[App] = &[
    App {
        label: "Comfy Desktop",
        needle: "comfy desktop",
    },
    App {
        label: "Comfy Desktop",
        needle: "comfyui-desktop",
    },
    App {
        label: "Comfy Desktop",
        needle: "comfy-desktop",
    },
    App {
        label: "ComfyUI",
        needle: "comfyui",
    },
    App {
        label: "LM Studio",
        needle: "lm studio",
    },
    App {
        label: "LM Studio",
        needle: "lm-studio",
    },
    App {
        label: "LM Studio",
        needle: "lmstudio",
    },
    App {
        label: "LM Studio",
        needle: "llmster",
    },
    App {
        label: "Ollama",
        needle: "ollama",
    },
    App {
        label: "llama.cpp",
        needle: "llama-server",
    },
    App {
        label: "KoboldCpp",
        needle: "koboldcpp",
    },
    App {
        label: "text-generation-webui",
        needle: "text-generation-webui",
    },
    App {
        label: "vLLM",
        needle: "vllm",
    },
    App {
        label: "LocalAI",
        needle: "local-ai",
    },
    App {
        label: "TabbyAPI",
        needle: "tabbyapi",
    },
    App {
        label: "Whisper",
        needle: "whisper",
    },
    App {
        label: "Kokoro",
        needle: "kokoro",
    },
    App {
        label: "Piper",
        needle: "piper",
    },
    App {
        label: "Jan",
        needle: "jan.exe",
    },
];

/// Runtimes an engine often runs under (probed when nothing better is known), and Docker's
/// port forwarders (a container's published port).
const RUNTIMES: &[&str] = &[
    "python",
    "pythonw",
    "uv",
    "uvicorn",
    "node",
    "bun",
    "deno",
    "com.docker.backend",
    "wslrelay",
    "docker-proxy",
    "vpnkit",
    "rootlessport",
];

/// System processes never worth a probe.
const SYSTEM: &[&str] = &[
    "system",
    "svchost",
    "lsass",
    "wininit",
    "services",
    "spoolsv",
    "smss",
    "csrss",
    "winlogon",
    "systemd",
    "systemd-resolved",
    "sshd",
    "cupsd",
    "launchd",
    "rapportd",
    "mdnsresponder",
];

fn stem(name: &str) -> String {
    let n = name.to_ascii_lowercase();
    let n = n.strip_suffix(".exe").unwrap_or(&n);
    n.to_string()
}

/// The app `l` is, if it is a known one.
pub fn app_of(l: &Listener) -> Option<App> {
    let hay = format!("{} {}", l.name, l.cmdline).to_ascii_lowercase();
    KNOWN.iter().copied().find(|a| hay.contains(a.needle))
}

/// Worth probing: a known app, or a runtime engines run under; never a system process.
pub fn worth_probing(l: &Listener) -> bool {
    let s = stem(&l.name);
    if SYSTEM.iter().any(|x| s == *x) {
        return false;
    }
    app_of(l).is_some()
        || RUNTIMES.iter().any(|r| {
            s == *r
                || (s.starts_with(r)
                    && s[r.len()..].chars().all(|c| c.is_ascii_digit() || c == '.'))
        })
}

/// Does `l` match a stored process signature (`name` and, if set, a piece of its command line)?
pub fn matches(l: &Listener, name: &str, needle: Option<&str>) -> bool {
    stem(&l.name) == stem(name)
        && needle.is_none_or(|n| {
            format!("{} {}", l.name, l.cmdline)
                .to_ascii_lowercase()
                .contains(&n.to_ascii_lowercase())
        })
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::Listener;
    use std::ptr::null_mut;
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, UNICODE_STRING};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// `(local address bytes, port, pid)` rows of the listener table for `af`.
    fn table(af: u16) -> Vec<(Vec<u8>, u16, u32)> {
        let mut size = 0u32;
        // SAFETY: a size query (null buffer) as documented.
        unsafe {
            GetExtendedTcpTable(
                null_mut(),
                &mut size,
                0,
                af as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        let mut buf = vec![0u8; size as usize + 8192];
        let mut size = buf.len() as u32;
        // SAFETY: the buffer is `size` bytes long.
        let r = unsafe {
            GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut size,
                0,
                af as u32,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if r != 0 || buf.len() < 4 {
            return vec![];
        }
        let u32_at = |o: usize| -> Option<u32> {
            buf.get(o..o + 4)
                .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
        };
        let n = u32_at(0).unwrap_or(0) as usize;
        let mut out = Vec::new();
        if af == AF_INET {
            // MIB_TCPROW_OWNER_PID: state, local addr, local port, remote addr, remote port, pid
            for i in 0..n {
                let o = 4 + i * 24;
                let (Some(addr), Some(port), Some(pid)) =
                    (u32_at(o + 4), u32_at(o + 8), u32_at(o + 20))
                else {
                    break;
                };
                let port = u16::from_be((port & 0xffff) as u16);
                out.push((addr.to_ne_bytes().to_vec(), port, pid));
            }
        } else {
            // MIB_TCP6ROW_OWNER_PID: local addr[16], scope, port, remote addr[16], scope, port, state, pid
            for i in 0..n {
                let o = 4 + i * 56;
                let (Some(addr), Some(port), Some(pid)) =
                    (buf.get(o..o + 16), u32_at(o + 20), u32_at(o + 52))
                else {
                    break;
                };
                let port = u16::from_be((port & 0xffff) as u16);
                out.push((addr.to_vec(), port, pid));
            }
        }
        out
    }

    fn reachable_here(addr: &[u8]) -> bool {
        match addr.len() {
            4 => addr[0] == 127 || addr.iter().all(|b| *b == 0),
            16 => {
                addr.iter().all(|b| *b == 0)
                    || (addr[..15].iter().all(|b| *b == 0) && addr[15] == 1)
            }
            _ => false,
        }
    }

    fn process(pid: u32) -> (String, String) {
        // SAFETY: plain Win32 calls on a handle we open and close here.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return (String::new(), String::new());
            }
            let mut path = vec![0u16; 1024];
            let mut len = path.len() as u32;
            let name = if QueryFullProcessImageNameW(h, 0, path.as_mut_ptr(), &mut len) != 0 {
                let full = String::from_utf16_lossy(&path[..len as usize]);
                full.rsplit(['\\', '/'])
                    .next()
                    .unwrap_or_default()
                    .to_string()
            } else {
                String::new()
            };
            let mut need = 0u32;
            let _ = NtQueryInformationProcess(
                h,
                ProcessCommandLineInformation,
                null_mut(),
                0,
                &mut need,
            );
            let mut cmd = String::new();
            if need > 0 && need < (1 << 20) {
                let mut buf = vec![0u64; (need as usize).div_ceil(8)];
                if NtQueryInformationProcess(
                    h,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr().cast(),
                    need,
                    &mut need,
                ) >= 0
                {
                    let us = &*(buf.as_ptr() as *const UNICODE_STRING);
                    if !us.Buffer.is_null() {
                        let s = std::slice::from_raw_parts(us.Buffer, us.Length as usize / 2);
                        cmd = String::from_utf16_lossy(s);
                    }
                }
            }
            CloseHandle(h);
            (name, cmd)
        }
    }

    pub fn listening() -> Vec<Listener> {
        let mut out = Vec::new();
        let mut names = std::collections::HashMap::new();
        for af in [AF_INET, AF_INET6] {
            for (addr, port, pid) in table(af) {
                if !reachable_here(&addr) || pid == 0 {
                    continue;
                }
                let (name, cmdline) = names.entry(pid).or_insert_with(|| process(pid)).clone();
                out.push(Listener {
                    port,
                    pid,
                    name,
                    cmdline,
                });
            }
        }
        out
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Listener;
    use std::collections::HashMap;

    /// `inode -> port` of the LISTEN sockets on loopback or all interfaces.
    fn sockets() -> HashMap<u64, u16> {
        let mut out = HashMap::new();
        for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(text) = std::fs::read_to_string(f) else {
                continue;
            };
            for line in text.lines().skip(1) {
                let c: Vec<&str> = line.split_whitespace().collect();
                if c.len() < 10 || c[3] != "0A" {
                    continue;
                }
                let Some((addr, port)) = c[1].split_once(':') else {
                    continue;
                };
                let here = addr.chars().all(|x| x == '0')
                    || addr == "0100007F"
                    || addr == "00000000000000000000000001000000";
                if !here {
                    continue;
                }
                if let (Ok(port), Ok(inode)) = (u16::from_str_radix(port, 16), c[9].parse::<u64>())
                {
                    out.insert(inode, port);
                }
            }
        }
        out
    }

    pub fn listening() -> Vec<Listener> {
        let socks = sockets();
        let mut out = Vec::new();
        let Ok(procs) = std::fs::read_dir("/proc") else {
            return out;
        };
        for p in procs.flatten() {
            let Some(pid) = p.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(fds) = std::fs::read_dir(p.path().join("fd")) else {
                continue;
            };
            let mut ports = Vec::new();
            for fd in fds.flatten() {
                let Ok(t) = std::fs::read_link(fd.path()) else {
                    continue;
                };
                let t = t.to_string_lossy();
                if let Some(i) = t.strip_prefix("socket:[").and_then(|s| s.strip_suffix(']'))
                    && let Ok(i) = i.parse::<u64>()
                    && let Some(port) = socks.get(&i)
                {
                    ports.push(*port);
                }
            }
            if ports.is_empty() {
                continue;
            }
            // the executable's file name (`comm` is cut at 15 characters), else `comm`
            let name = std::fs::read_link(p.path().join("exe"))
                .ok()
                .and_then(|x| x.file_name().map(|n| n.to_string_lossy().to_string()))
                .unwrap_or_else(|| {
                    std::fs::read_to_string(p.path().join("comm"))
                        .unwrap_or_default()
                        .trim()
                        .to_string()
                });
            let cmdline = std::fs::read(p.path().join("cmdline"))
                .map(|b| {
                    String::from_utf8_lossy(&b)
                        .replace('\0', " ")
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            for port in ports {
                out.push(Listener {
                    port,
                    pid,
                    name: name.clone(),
                    cmdline: cmdline.clone(),
                });
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Listener;
    use std::collections::HashMap;

    pub fn listening() -> Vec<Listener> {
        let Ok(o) = std::process::Command::new("lsof")
            .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"])
            .output()
        else {
            return vec![];
        };
        let cmds: HashMap<u32, String> = std::process::Command::new("ps")
            .args(["-axo", "pid=,command="])
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .filter_map(|l| {
                        let l = l.trim_start();
                        let (pid, cmd) = l.split_once(' ')?;
                        Some((pid.parse().ok()?, cmd.trim().to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut out = Vec::new();
        let (mut pid, mut name) = (0u32, String::new());
        for line in String::from_utf8_lossy(&o.stdout).lines() {
            match line.split_at(1.min(line.len())) {
                ("p", v) => pid = v.parse().unwrap_or(0),
                ("c", v) => name = v.to_string(),
                ("n", v) => {
                    let Some((host, port)) = v.rsplit_once(':') else {
                        continue;
                    };
                    let here = matches!(host, "*" | "127.0.0.1" | "[::1]" | "localhost" | "[::]");
                    if let (true, Ok(port)) = (here, port.parse::<u16>()) {
                        let cmdline = cmds.get(&pid).cloned().unwrap_or_default();
                        out.push(Listener {
                            port,
                            pid,
                            name: name.clone(),
                            cmdline,
                        });
                    }
                }
                _ => {}
            }
        }
        out
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    pub fn listening() -> Vec<super::Listener> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(name: &str, cmd: &str) -> Listener {
        Listener {
            port: 7791,
            pid: 1,
            name: name.into(),
            cmdline: cmd.into(),
        }
    }

    #[test]
    fn apps_and_runtimes_are_told_apart() {
        let comfy = l(
            "python.exe",
            r"C:\Docs\ComfyUI\.venv\Scripts\python.exe C:\Docs\ComfyUI\main.py --port 7791",
        );
        assert_eq!(app_of(&comfy).map(|a| a.label), Some("ComfyUI"));
        let desk = l(
            "python.exe",
            r"C:\Program Files\Comfy Desktop\resources\ComfyUI\main.py",
        );
        assert_eq!(app_of(&desk).map(|a| a.label), Some("Comfy Desktop"));
        assert_eq!(
            app_of(&l("ollama.exe", "ollama serve")).map(|a| a.label),
            Some("Ollama")
        );
        assert!(worth_probing(&l("python3.12.exe", "python tools/serve.py")));
        assert!(worth_probing(&l("node", "node server.js")));
        assert!(!worth_probing(&l("svchost.exe", "")));
        assert!(!worth_probing(&l("chrome.exe", "")));
        assert!(
            !worth_probing(&l("pythonista", "")),
            "a runtime's name, then digits only"
        );
        assert!(matches(&comfy, "python.exe", Some("comfyui")));
        assert!(matches(&comfy, "PYTHON", None));
        assert!(!matches(&comfy, "python.exe", Some("koboldcpp")));
    }

    #[test]
    fn this_process_listening_is_seen() {
        let s = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = s.local_addr().unwrap().port();
        let me = std::process::id();
        let all = listening();
        let found = all.iter().find(|l| l.port == port);
        if cfg!(any(windows, target_os = "linux")) {
            let found =
                found.unwrap_or_else(|| panic!("port {port} not in {} listeners", all.len()));
            assert_eq!(found.pid, me);
            assert!(!found.name.is_empty());
        }
    }
}
