//! Which processes have `niceazo.dll` mapped, right now, and what could not be read.
//!
//! This answers a question the bus cannot. The bus knows every process that *claimed a slot* —
//! a producer, or a reader that got as far as `createBuffers`. The interesting failures never got
//! that far: the OBS that was refused on 2026-12-28 had the driver mapped, a live ASIO object,
//! and no slot at all. Only the module lists of the machine's processes show a thing like that,
//! and the same walk answers the ordinary question - "is anything in the way before I replace
//! this DLL?".
//!
//! Two process enumerations are run side by side, and that is not decoration: during development
//! the Toolhelp snapshot reported 52 processes on a machine where the module APIs' own list said
//! several times that many, and a walk that printed names without printing its own reach would
//! have said "nobody has the driver mapped" about a machine where OBS had had it mapped for an
//! hour. A medium-integrity process cannot see everything on a working Windows machine. The
//! honest output says which of the two sentences it is saying.

/// One process that has the driver mapped.
#[derive(Debug, Clone)]
pub struct Host {
    pub pid: u32,
    /// The executable's own name, asked of the process that was opened to look at its modules, so
    /// it is available exactly when the match is.
    pub exe: String,
    /// How many modules the process listed. A match found in one module out of four hundred is as
    /// real as one found out of twelve, and the number is what lets a reader see that the walk is
    /// reading real module lists and not a stub.
    pub modules: usize,
}

/// What the machine's own process-list APIs admit to seeing, counted by the same process that is
/// about to make a claim about its contents.
#[derive(Debug, Default, Clone)]
pub struct Counts {
    /// `EnumProcesses`, the list the module APIs are built on.
    pub enum_processes: usize,
    /// `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)`.
    pub toolhelp: usize,
    /// Why an enumeration failed outright.
    pub notes: Vec<String>,
}

/// The walk, and its accounting.
#[derive(Debug, Default, Clone)]
pub struct Walk {
    /// The module name this walk looked for, kept so the sentences it prints name the thing they
    /// are about instead of assuming which DLL the reader has in mind.
    pub module: String,
    pub hosts: Vec<Host>,
    /// Processes whose module list was read to the end.
    pub scanned: usize,
    /// Processes where no handle could be had, or the module list was refused: another user's, a
    /// service, a protected one. These are the ones that could hold the DLL unseen, which is why
    /// the count is printed next to any claim of absence.
    pub refused: usize,
    /// Processes whose module list came back `ERROR_PARTIAL_COPY`: the other bitness, seen from
    /// this one. Not a wall and not a match - a category of its own because the two mean different
    /// things to whoever is deciding whether to replace a DLL.
    pub other_bitness: usize,
    /// Why the whole walk failed, when it did.
    pub error: Option<String>,
    /// What each API saw, from this process at this moment.
    pub counts: Counts,
}

impl Walk {
    /// Every line the panel should print, including the lines about what it could not see.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(error) = &self.error {
            out.push(format!("could not walk processes: {error}"));
            return out;
        }
        if self.hosts.is_empty() {
            // Two sentences, not one: the difference between them is whether the person reading
            // this can go ahead and replace the file.
            let name = if self.module.is_empty() {
                "the module"
            } else {
                self.module.as_str()
            };
            out.push(if self.refused == 0 && self.other_bitness == 0 {
                format!("nothing on this machine has {name} mapped")
            } else {
                format!("no process I could read has {name} mapped")
            });
        }
        for host in &self.hosts {
            out.push(format!(
                "pid {:>6}  {:<22} {:>4} modules",
                host.pid, host.exe, host.modules
            ));
        }
        out.push(format!(
            "read {}, refused {}, other bitness {}",
            self.scanned, self.refused, self.other_bitness
        ));
        out.push(format!(
            "this process can enumerate {} processes (EnumProcesses) and {} (Toolhelp)",
            self.counts.enum_processes, self.counts.toolhelp
        ));
        for note in &self.counts.notes {
            out.push(format!("enumeration: {note}"));
        }
        out
    }
}

/// Seconds into "3 h 12 m" or "41 s" — the shape a person compares against "I rebuilt at 16:42".
/// Shared, because a DLL's age and a host's uptime have to be readable in the same words side by
/// side for the comparison to be made at all.
pub fn human_duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds} s");
    }
    let minutes = seconds / 60;
    if minutes < 60 {
        return format!("{} m {} s", minutes, seconds % 60);
    }
    format!("{} h {} m", minutes / 60, minutes % 60)
}

/// The last component of a Windows path, whichever separator it uses.
fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

#[cfg(windows)]
pub fn walk(dll_name: &str) -> Walk {
    imp::walk(dll_name)
}

#[cfg(not(windows))]
pub fn walk(_dll_name: &str) -> Walk {
    Walk {
        error: Some("the module walk is a Windows reading".to_string()),
        ..Walk::default()
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    // The crate denies `unsafe`; this is the door that says why, the way `nice-azo`'s `bus` does
    // for its own. Everything unsafe here is one shape: a process or snapshot handle, a
    // fixed-capacity API buffer, and the size of that buffer passed next to it.

    use super::{Counts, Host, Walk, file_name};
    use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, HMODULE, WIN32_ERROR};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::{
        EnumProcessModulesEx, EnumProcesses, GetModuleFileNameExW, LIST_MODULES_ALL,
    };
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
        QueryFullProcessImageNameW,
    };

    /// A process's module list, and what was found in it.
    enum Outcome {
        Listed {
            count: usize,
            hit: Option<String>,
        },
        /// The list came back incomplete, which is what these APIs do across bitness. Nothing in
        /// it may be trusted - including the absence of a match.
        Partial,
        Denied,
    }

    pub fn counts() -> Counts {
        let mut out = Counts::default();
        match pids() {
            Ok(list) => out.enum_processes = list.len(),
            Err(why) => out.notes.push(format!("EnumProcesses: {why}")),
        }
        match toolhelp_pids() {
            Ok(list) => out.toolhelp = list.len(),
            Err(why) => out.notes.push(format!("CreateToolhelp32Snapshot: {why}")),
        }
        out
    }

    pub fn walk(dll_name: &str) -> Walk {
        let want = dll_name.to_ascii_lowercase();
        let mut out = Walk {
            counts: counts(),
            module: dll_name.to_string(),
            ..Walk::default()
        };
        let pids = match pids() {
            Ok(pids) => pids,
            Err(why) => {
                out.error = Some(why);
                return out;
            }
        };
        for pid in pids {
            if pid == 0 {
                // The idle process. It has no modules worth the attempt.
                continue;
            }
            match inspect(pid, &want) {
                Outcome::Listed {
                    count,
                    hit: Some(exe),
                } => out.hosts.push(Host {
                    pid,
                    exe,
                    modules: count,
                }),
                Outcome::Listed { .. } => out.scanned += 1,
                Outcome::Partial => out.other_bitness += 1,
                Outcome::Denied => out.refused += 1,
            }
        }
        out.hosts.sort_by_key(|host| host.pid);
        out
    }

    /// Every process id, as `EnumProcesses` reports it.
    fn pids() -> Result<Vec<u32>, String> {
        // The API's own contract: it never fails for a list that is too long, it reports how much
        // room it needed, so the array is doubled and the call repeated.
        let mut buffer = vec![0u32; 4096];
        for _ in 0..5 {
            let mut needed = 0u32;
            let listed = unsafe {
                // SAFETY: the array and its size in bytes travel together, and `needed` is a
                // writable out-parameter.
                EnumProcesses(
                    buffer.as_mut_ptr(),
                    size_of_val(buffer.as_slice()) as u32,
                    &mut needed,
                )
            };
            if listed.is_err() {
                return Err("the call failed".to_string());
            }
            let count = needed as usize / size_of::<u32>();
            if count >= buffer.len() {
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            buffer.truncate(count);
            return Ok(buffer);
        }
        Err("the list never fitted".to_string())
    }

    fn toolhelp_pids() -> Result<Vec<u32>, String> {
        let snapshot = unsafe {
            // SAFETY: a snapshot borrows nothing; the handle is closed on every path below.
            CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
        }
        .map_err(|error| error.to_string())?;
        let mut out = Vec::new();
        // `dwSize` tells Toolhelp which version of the struct it is filling, so every entry gets a
        // freshly zeroed one with the size set: the API writes into the caller's buffer, and a
        // stale size is how an overrun starts.
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = unsafe {
            // SAFETY: `snapshot` is live, `entry.dwSize` is set, the rest is zeroed.
            Process32FirstW(snapshot, &mut entry)
        }
        .is_ok();
        while more {
            out.push(entry.th32ProcessID);
            entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            more = match unsafe {
                // SAFETY: the same live snapshot, a fresh struct with `dwSize` set.
                Process32NextW(snapshot, &mut entry)
            } {
                Ok(()) => true,
                // Reaching the end of the list arrives as an error code like any other, so "the
                // list ended" and "the walk gave up" are only distinguishable by asking which code
                // this was - and printing the second as the first is how a tool ends up claiming
                // that nobody has a DLL.
                Err(error) => {
                    if error.code() != ERROR_NO_MORE_FILES.to_hresult() {
                        out.push(0);
                    }
                    false
                }
            };
        }
        unsafe {
            // SAFETY: the handle came from the snapshot call in this function.
            let _ = CloseHandle(snapshot);
        }
        Ok(out)
    }

    /// One process: read its module list, look for the driver, and get its name while the handle
    /// that proved the match is still open.
    fn inspect(pid: u32, want: &str) -> Outcome {
        // Both rights, because both APIs need them: `PROCESS_VM_READ` reads the module array out
        // of the target's address space, `PROCESS_QUERY_INFORMATION` identifies the process.
        let Ok(process) = (unsafe {
            // SAFETY: `pid` came from the machine's own list; the handle is closed on every path
            // below, including the early returns.
            OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
        }) else {
            return Outcome::Denied;
        };

        let mut modules = [HMODULE::default(); 1024];
        let mut needed = 0u32;
        let listed = unsafe {
            // SAFETY: the array and its size in bytes travel together; `needed` is writable.
            EnumProcessModulesEx(
                process,
                modules.as_mut_ptr(),
                size_of_val(modules.as_slice()) as u32,
                &mut needed,
                LIST_MODULES_ALL,
            )
        };
        let outcome = match listed {
            Err(error) => {
                // `ERROR_PARTIAL_COPY`, named through `WIN32_ERROR` so the value is spelled where
                // the meaning is explained rather than in a hex literal three lines from here.
                if error.code() == WIN32_ERROR(299).to_hresult() {
                    Outcome::Partial
                } else {
                    Outcome::Denied
                }
            }
            Ok(()) => {
                let count = (needed as usize / size_of::<HMODULE>()).min(modules.len());
                let mut hit = None;
                let mut name = [0u16; 1024];
                for module in &modules[..count] {
                    let len = unsafe {
                        // SAFETY: `process` and `module` came from the calls above; the buffer and
                        // its capacity in characters travel together.
                        GetModuleFileNameExW(Some(process), Some(*module), &mut name)
                    };
                    if len == 0 {
                        continue;
                    }
                    let path = String::from_utf16_lossy(&name[..len as usize]);
                    if file_name(&path).eq_ignore_ascii_case(want) {
                        hit = Some(exe_name(&process));
                        break;
                    }
                }
                Outcome::Listed { count, hit }
            }
        };
        unsafe {
            // SAFETY: `process` came from `OpenProcess` in this function.
            let _ = CloseHandle(process);
        }
        outcome
    }

    /// The executable of a process this function already holds a handle to.
    fn exe_name(process: &windows::Win32::Foundation::HANDLE) -> String {
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let asked = unsafe {
            // SAFETY: `process` is a live handle from the caller; the buffer and its capacity in
            // characters are passed together, and `len` is both the capacity in and the length
            // out, which is what this API wants.
            QueryFullProcessImageNameW(
                *process,
                PROCESS_NAME_FORMAT(0),
                windows::core::PWSTR(buffer.as_mut_ptr()),
                &mut len,
            )
        };
        if asked.is_err() {
            return "?".to_string();
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        file_name(&path).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::Walk;

    #[test]
    fn a_walk_that_read_everything_and_one_that_hit_a_wall_do_not_say_the_same_thing() {
        let mut clean = Walk {
            module: "niceazo.dll".to_string(),
            ..Walk::default()
        };
        clean.scanned = 300;
        let text = clean.lines().join(" | ");
        assert!(
            text.contains("nothing on this machine has niceazo.dll mapped"),
            "the sentence should name the module it looked for: {text}"
        );

        let mut blind = Walk {
            module: "niceazo.dll".to_string(),
            ..Walk::default()
        };
        blind.scanned = 41;
        blind.refused = 35;
        let text = blind.lines().join(" | ");
        assert!(text.contains("no process I could read has"), "{text}");
        assert!(text.contains("refused 35"), "{text}");
        assert!(
            !text.contains("nothing on this machine"),
            "a walk that hit a wall must not claim absence: {text}"
        );
    }

    #[test]
    fn a_host_is_named_with_its_pid_and_the_module_count_that_found_it() {
        let mut walk = Walk::default();
        walk.hosts.push(super::Host {
            pid: 13160,
            exe: "obs64.exe".to_string(),
            modules: 214,
        });
        let text = walk.lines().join(" | ");
        assert!(text.contains("13160"), "{text}");
        assert!(text.contains("obs64.exe"), "{text}");
        assert!(text.contains("214 modules"), "{text}");
        assert!(
            !text.contains("no process I could read has"),
            "a walk that found something should not open with an apology: {text}"
        );
    }

    #[test]
    fn both_path_separators_are_separators() {
        assert_eq!(
            super::file_name(r"C:\Users\Per Lindgren\target\release\niceazo.dll"),
            "niceazo.dll"
        );
        assert_eq!(super::file_name("niceazo.dll"), "niceazo.dll");
    }
}
