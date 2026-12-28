//! Which processes have `niceazo.dll` mapped, right now, and what could not be read.
//!
//! This answers a question the bus cannot. The bus knows every process that *claimed a slot* —
//! a producer, or a reader that got as far as `createBuffers`. The interesting failures never got
//! that far: the OBS that was refused on 2026-12-28 had the driver mapped, a live ASIO object,
//! and no slot at all. Only the module lists of the machine's processes show a thing like that,
//! and the same walk answers the ordinary question - "is anything in the way before I replace
//! this DLL?".
//!
//! Three process enumerations are run, and that is not decoration. Measured on the machine this
//! was written on, in the same second, from two processes at once: the panel's own
//! `EnumProcesses` and its `CreateToolhelp32Snapshot` both returned **53** process ids, while a
//! PowerShell process asking `NtQuerySystemInformation(SystemProcessInformation)` - the list
//! `Get-Process` is built on - returned **327**, including the pid of the OBS that had the driver
//! mapped. The panel printed "nothing on this machine has niceazo.dll mapped" next to `refused 0`,
//! which was a true report of its own walk and a false statement about the machine: both of the
//! APIs it trusted were showing it a filtered view, and neither of them said so. So the walk now
//! asks the third one too, walks the union of all three, and prints the three counts. Where they
//! disagree the walk may report what it found; it may not report that nothing is there.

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
    /// `NtQuerySystemInformation(SystemProcessInformation)`, the kernel's own list and the one
    /// `Get-Process` uses. This is the reference: it is the only one of the three that was shown
    /// the OBS the other two did not report.
    pub system_information: usize,
    /// Why an enumeration failed outright.
    pub notes: Vec<String>,
}

impl Counts {
    /// The largest of the three. Read as "how many processes this machine has, as far as any of
    /// these APIs will say", which is what an absence claim has to be measured against.
    pub fn widest(&self) -> usize {
        self.enum_processes
            .max(self.toolhelp)
            .max(self.system_information)
    }

    /// Whether the three agree about how many processes exist. When they do not, the disagreement
    /// is the finding: one of these APIs is showing this process less than the machine has, and no
    /// sentence about absence can be made from a list of unknown reach.
    pub fn agree(&self) -> bool {
        self.enum_processes == self.toolhelp && self.toolhelp == self.system_information
    }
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
    /// Process ids this walk looked at. It is not simply `EnumProcesses`'s list: the three APIs
    /// disagree on this machine's reach, and the union is the widest claim any of them supports.
    pub looked: usize,
    /// Whether this process can see itself in the lists it is about to make claims about. The
    /// simplest completeness test there is: every one of these APIs is documented to include the
    /// caller, so a list without it is not the machine's list at all.
    pub self_seen: bool,
    /// The process that started this one, and whether the walk could see it.
    ///
    /// This is the completeness check that needs no enumeration to agree with anything: a panel
    /// opened by a driver's `controlPanel` has a parent that *provably* has the driver mapped - it is
    /// executing the driver right now - and if that pid is missing from the lists, then the lists are
    /// not the machine's, however tidily they agree with each other. Which is the exact case the
    /// three counts cannot catch: a filtered view can be filtered consistently.
    pub parent: Option<u32>,
    pub parent_seen: bool,
    /// Ids that were in the lists and deliberately not looked at: the idle process, which has no
    /// module list to read. Subtracting this from the machine's count is what makes an honest
    /// sentence about absence reachable at all - without it, a panel on a machine where nobody has
    /// the driver mapped still owes the reader "I could read 52 of 53", forever, about a process
    /// that could not have the DLL mapped if it tried.
    pub idle: usize,
    /// Why the whole walk failed, when it did.
    pub error: Option<String>,
    /// What each API saw, from this process at this moment.
    pub counts: Counts,
}

impl Walk {
    /// Whether the walk knows of a process that certainly exists and was in none of its lists.
    fn blind_parent(&self) -> bool {
        self.parent.is_some() && !self.parent_seen
    }

    /// Every line the panel should print, including the lines about what it could not see.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(error) = &self.error {
            out.push(format!("could not walk processes: {error}"));
            return out;
        }
        if self.hosts.is_empty() {
            // Three sentences, chosen by how much of the machine the walk can prove it read: the
            // difference between them is whether the person reading this may go ahead and replace
            // the file, and the panel has no right to grant that on a list it cannot bound.
            let name = if self.module.is_empty() {
                "the module"
            } else {
                self.module.as_str()
            };
            let blind = self.refused + self.other_bitness;
            // A parent the lists never mentioned is a hole in them that no agreement between them
            // can fill: that process exists - it started this one - and not one of the three said
            // so. This is the case the counts cannot catch on their own, because a filtered view can
            // be filtered consistently.
            let hole = !self.self_seen || self.blind_parent();
            // What the lists mentioned that this walk never reached. The idle process counts as
            // accounted for rather than unseen: it is in every list, has no module list to read, and
            // a panel that held it against its own reach would never get to say anything at all.
            let unseen = self.counts.widest().saturating_sub(self.looked + self.idle);
            out.push(
                if self.looked > 0 && blind == 0 && unseen == 0 && self.counts.agree() && !hole {
                    format!("nothing on this machine has {name} mapped")
                } else if blind == 0 && unseen > 0 && !hole {
                    // The case the panel got wrong once: nothing was refused, because the machine never
                    // told this process those other processes exist.
                    format!(
                        "no process I could read has {name} mapped - and I could read {0} of the \
                     machine's {widest} processes, so this is not a claim that nobody has it",
                        self.looked + self.idle,
                        widest = self.counts.widest()
                    )
                } else {
                    format!("no process I could read has {name} mapped")
                },
            );
        }
        for host in &self.hosts {
            out.push(format!(
                "pid {:>6}  {:<22} {:>4} modules",
                host.pid, host.exe, host.modules
            ));
        }
        out.push(format!(
            "looked at {}, read {}, refused {}, other bitness {}",
            self.looked, self.scanned, self.refused, self.other_bitness
        ));
        // The three counts, always: this line is what turned "nobody has it" from a false claim
        // into a finding about the machine, and it has to be visible even on a run where all three
        // agree, or a reader cannot tell agreement from a walk that only asked one API.
        out.push(format!(
            "process lists from this process: EnumProcesses {}, Toolhelp {}, \
             SystemProcessInformation {}",
            self.counts.enum_processes, self.counts.toolhelp, self.counts.system_information
        ));
        if !self.counts.agree() {
            out.push(
                "these lists disagree, so this process is not being shown the whole machine by at \
                 least one of them - treat an absence above as \"not seen\", never as \"not there\""
                    .to_string(),
            );
        }
        if !self.self_seen {
            out.push(format!(
                "this process (pid {}) is not in the lists below, and every one of those APIs is \
                 documented to include the caller - so what follows describes a subset of this \
                 machine chosen by something else",
                std::process::id()
            ));
        }
        if let Some(pid) = self.parent.filter(|_| !self.parent_seen) {
            out.push(format!(
                "the process that started this panel (pid {pid}) is in none of those lists, so they \
                 are not the machine's list - this walk is being shown a filtered set, and an \
                 absence in it means nothing"
            ));
        }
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
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_NO_MORE_FILES, HMODULE, STATUS_INFO_LENGTH_MISMATCH, WIN32_ERROR,
    };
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
    use windows::Win32::System::WindowsProgramming::SYSTEM_PROCESS_INFORMATION;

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

    /// The three process lists, taken in one go: what each returned, and the union of their ids.
    ///
    /// The union rather than the best of them, because *which* one is filtered is not knowable
    /// from inside the process that is being filtered: on the machine this was written on, the two
    /// APIs that document themselves as complete both returned 53 ids while the kernel's own list
    /// returned 327. Picking either would have been a guess about which lie to believe.
    fn survey() -> (Counts, Vec<u32>, usize) {
        let mut counts = Counts::default();
        let mut all = Vec::new();
        // Three distinct fields borrowed at once, which is what the borrow checker is being asked
        // to see here: the array is three mutable borrows of three different `usize`s.
        for (name, list, seen) in [
            (
                "EnumProcesses",
                enum_processes_pids(),
                &mut counts.enum_processes as &mut usize,
            ),
            (
                "CreateToolhelp32Snapshot",
                toolhelp_pids(),
                &mut counts.toolhelp,
            ),
            (
                "NtQuerySystemInformation(SystemProcessInformation)",
                system_information_pids(),
                &mut counts.system_information,
            ),
        ] {
            match list {
                Ok(list) => {
                    *seen = list.len();
                    all.extend(list);
                }
                // A list that failed outright is recorded as a count of zero and a sentence, never
                // silently skipped: a walk that quietly asked two of three APIs would print
                // agreement between the two it asked.
                Err(why) => counts.notes.push(format!("{name}: {why}")),
            }
        }
        // The idle process is in every list and has no module list to read, so it is dropped - but
        // remembered, because "the machine has 53 processes and I read 52 of them" is only a
        // confession if the one left over is a process that could have held the module.
        let idle = usize::from(all.contains(&0));
        all.retain(|pid| *pid != 0);
        all.sort_unstable();
        all.dedup();
        (counts, all, idle)
    }

    pub fn walk(dll_name: &str) -> Walk {
        let want = dll_name.to_ascii_lowercase();
        let (counts, pids, idle) = survey();
        let parent = parent_pid();
        let me = std::process::id();
        let mut out = Walk {
            counts,
            looked: pids.len(),
            idle,
            self_seen: pids.contains(&me),
            parent,
            parent_seen: parent.is_some_and(|ppid| pids.contains(&ppid)),
            module: dll_name.to_string(),
            ..Walk::default()
        };
        if pids.is_empty() {
            out.error = Some(
                "no process list could be read: every enumeration API was refused, so nothing here \
                 can be said about who has the module mapped"
                    .to_string(),
            );
            return out;
        }
        for pid in pids {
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
    fn enum_processes_pids() -> Result<Vec<u32>, String> {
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

    /// Every process id, as the kernel reports it: the list `Get-Process` is built on, and the one
    /// that here showed a process the other two did not. It is also the only one of the three that
    /// needs no handle and no rights, so a refusal means something different from the other two.
    fn system_information_pids() -> Result<Vec<u32>, String> {
        // The class's own contract: too small a buffer is answered with
        // `STATUS_INFO_LENGTH_MISMATCH` and the size that would have fitted, so the buffer is
        // grown and the call repeated. It starts at a megabyte because a machine with a few hundred
        // processes needs about that, and one round trip is worth more than three.
        let mut length = 1 << 20usize;
        for _ in 0..6 {
            let mut buffer = vec![0u8; length];
            let mut needed = 0u32;
            let status = unsafe {
                // SAFETY: the buffer and its length travel together; `needed` is writable; the
                // struct the buffer is read as below is the layout this class is documented to
                // fill, and every entry is read before the pointer is advanced by the entry's own
                // `NextEntryOffset`.
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    buffer.as_mut_ptr().cast(),
                    length as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                length = (needed as usize).max(length * 2);
                continue;
            }
            // `NTSTATUS` is a bare `i32` newtype with no result helpers of its own: negative is an
            // error, zero and positive are not, which is worth stating because it is the one place
            // in this file where a call's success is not a `Result`.
            if status.0 < 0 {
                return Err(format!("status {:#010x}", status.0 as u32));
            }
            let mut out = Vec::new();
            let mut at = buffer.as_ptr();
            let end = unsafe {
                // SAFETY: one past the last byte of the same buffer, used only as a bound.
                buffer.as_ptr().add(length)
            };
            // The `guard` is not paranoia about the API: an entry whose `NextEntryOffset` is zero
            // ends the list, and one that points backwards would otherwise be an infinite loop in
            // a panel that is meant to be reading the machine, not hanging on it.
            for _ in 0..100_000usize {
                if at as usize + size_of::<SYSTEM_PROCESS_INFORMATION>() > end as usize {
                    break;
                }
                let entry = unsafe {
                    // SAFETY: bounded above; entries are followed by variable-length data, so the
                    // read is unaligned-safe rather than assuming an alignment this buffer makes no
                    // promise about.
                    (at as *const SYSTEM_PROCESS_INFORMATION).read_unaligned()
                };
                out.push(entry.UniqueProcessId.0 as usize as u32);
                if entry.NextEntryOffset == 0 {
                    return Ok(out);
                }
                at = unsafe {
                    // SAFETY: `at + offset` is inside the buffer or the bound check above stops the
                    // next iteration.
                    at.add(entry.NextEntryOffset as usize)
                };
            }
            return Err("the list did not end".to_string());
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

    /// The process that started this one, taken from the `th32ParentProcessID` of this process's own
    /// entry in a snapshot. `None` when this process is not in the snapshot at all - which is itself
    /// the finding [`Walk::self_seen`] is there to report, not a detail to hide behind a fallback.
    fn parent_pid() -> Option<u32> {
        let me = std::process::id();
        let snapshot = unsafe {
            // SAFETY: a snapshot borrows nothing; the handle is closed before every return below.
            CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
        }
        .ok()?;
        let fresh = || PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut entry = fresh();
        let mut parent = None;
        let mut more = unsafe {
            // SAFETY: live snapshot, `dwSize` set, the rest zeroed.
            Process32FirstW(snapshot, &mut entry)
        }
        .is_ok();
        while more {
            if entry.th32ProcessID == me {
                parent = Some(entry.th32ParentProcessID);
                break;
            }
            entry = fresh();
            more = unsafe {
                // SAFETY: the same live snapshot and a fresh struct with `dwSize` set.
                Process32NextW(snapshot, &mut entry)
            }
            .is_ok();
        }
        unsafe {
            // SAFETY: the handle came from the snapshot call in this function.
            let _ = CloseHandle(snapshot);
        }
        parent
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
    use super::{Counts, Walk};

    /// A walk that read the whole machine, as far as all three of its own APIs agree on what that
    /// is: 300 ids from each, 300 looked at, none refused.
    fn whole_machine() -> Walk {
        Walk {
            module: "niceazo.dll".to_string(),
            scanned: 300,
            looked: 300,
            self_seen: true,
            parent: Some(1),
            parent_seen: true,
            counts: Counts {
                enum_processes: 300,
                toolhelp: 300,
                system_information: 300,
                notes: Vec::new(),
            },
            ..Walk::default()
        }
    }

    /// The check that does not need the three APIs to disagree: a panel started by a driver's
    /// `controlPanel` has a parent that is executing the driver at that instant, so a parent missing
    /// from the lists is proof that the lists are not the machine's - even when all three agree,
    /// which is exactly how a filtered view looks.
    #[test]
    fn a_list_that_omits_the_process_that_started_this_one_is_not_the_machines_list() {
        let mut orphan = whole_machine();
        orphan.parent = Some(46_264);
        orphan.parent_seen = false;
        let text = orphan.lines().join(" | ");
        assert!(
            !text.contains("nothing on this machine"),
            "the parent is proof of a hole, whatever the counts say: {text}"
        );
        assert!(text.contains("46264"), "the hole should be named: {text}");

        // And the same for the caller's own pid, which no complete list may leave out.
        let mut invisible = whole_machine();
        invisible.self_seen = false;
        let text = invisible.lines().join(" | ");
        assert!(
            !text.contains("nothing on this machine"),
            "a list without its own caller is not a list of the machine: {text}"
        );
        assert!(text.contains("documented to include the caller"), "{text}");
    }

    #[test]
    fn a_walk_that_read_everything_and_one_that_hit_a_wall_do_not_say_the_same_thing() {
        let text = whole_machine().lines().join(" | ");
        assert!(
            text.contains("nothing on this machine has niceazo.dll mapped"),
            "the sentence should name the module it looked for: {text}"
        );

        let mut blind = whole_machine();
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

    /// The failure measured on the machine this panel runs on: the process-list APIs agreed with
    /// each other at 53 ids and disagreed with the kernel's list of 327, nothing was refused -
    /// because the processes that were missing were never mentioned - and the panel printed
    /// "nothing on this machine has niceazo.dll mapped" while OBS had it mapped. A walk is allowed
    /// to report absence only against a universe it can bound, so `refused 0` alone must never be
    /// enough.
    #[test]
    fn a_walk_whose_own_lists_disagree_may_not_claim_absence_even_with_nothing_refused() {
        let mut filtered = whole_machine();
        filtered.counts.enum_processes = 53;
        filtered.counts.toolhelp = 53;
        filtered.counts.system_information = 327;
        filtered.looked = 53;
        filtered.scanned = 52;
        let text = filtered.lines().join(" | ");
        assert!(
            !text.contains("nothing on this machine"),
            "the claim that started this test: {text}"
        );
        assert!(text.contains("not a claim that nobody has it"), "{text}");
        assert!(text.contains("53"), "{text}");
        assert!(text.contains("327"), "{text}");
        assert!(
            text.contains("not seen"),
            "the disagreement itself has to be said out loud: {text}"
        );

        // And the counts do not have to disagree for the walk to be too small to swear by: a walk
        // that looked at nothing says nothing about the machine.
        let empty = Walk {
            module: "niceazo.dll".to_string(),
            ..Walk::default()
        };
        let text = empty.lines().join(" | ");
        assert!(
            !text.contains("nothing on this machine"),
            "a walk that looked at no process has not read the machine: {text}"
        );
    }

    /// The counterpart of the test above: with the idle process accounted for, a walk that read
    /// everything else and hit no wall says the plain sentence. Without this, "nothing has it
    /// mapped" would be unreachable on a real machine, because every process list contains a pid 0
    /// that has no module list to read - and a reading that can never come out clean is not a
    /// reading, it is a hedge.
    #[test]
    fn a_walk_that_read_everything_but_the_idle_process_may_say_the_machine_is_clear() {
        let mut clear = whole_machine();
        clear.counts.enum_processes = 53;
        clear.counts.toolhelp = 53;
        clear.counts.system_information = 53;
        clear.looked = 52;
        clear.scanned = 52;
        clear.idle = 1;
        let text = clear.lines().join(" | ");
        assert!(
            text.contains("nothing on this machine has niceazo.dll mapped"),
            "the idle process is not a gap in the walk: {text}"
        );
    }

    #[test]
    fn the_widest_list_is_the_one_an_absence_claim_is_measured_against() {
        let counts = Counts {
            enum_processes: 53,
            toolhelp: 53,
            system_information: 327,
            notes: Vec::new(),
        };
        assert_eq!(counts.widest(), 327);
        assert!(!counts.agree());
        assert!(
            Counts {
                enum_processes: 5,
                toolhelp: 5,
                system_information: 5,
                notes: Vec::new(),
            }
            .agree()
        );
    }

    #[test]
    fn a_host_is_named_with_its_pid_and_the_module_count_that_found_it() {
        let mut walk = whole_machine();
        walk.scanned = 299;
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
