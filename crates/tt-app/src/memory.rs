use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryStats {
    pub working_set_mb: f32,
    pub private_mb: f32,
}

impl MemoryStats {
    /// Returns `true` when both `working_set_mb` and `private_mb` render identically
    /// under the About tab's `{:.2} MB` format.
    pub fn display_eq(self, other: Self) -> bool {
        round_mb_hundredths(self.working_set_mb) == round_mb_hundredths(other.working_set_mb)
            && round_mb_hundredths(self.private_mb) == round_mb_hundredths(other.private_mb)
    }
}

#[inline]
fn round_mb_hundredths(mb: f32) -> i64 {
    if !mb.is_finite() {
        return i64::MIN;
    }
    ((mb as f64) * 100.0).round() as i64
}

/// Returns `true` if the displayed UI + worker memory values are identical at `{:.2} MB`
/// precision (treating any `None` <-> `Some` transition of `worker_mem` as changed).
pub fn memory_stats_pair_display_eq(
    a_self: MemoryStats,
    a_worker: Option<MemoryStats>,
    b_self: MemoryStats,
    b_worker: Option<MemoryStats>,
) -> bool {
    if !a_self.display_eq(b_self) {
        return false;
    }
    match (a_worker, b_worker) {
        (None, None) => true,
        (Some(a), Some(b)) => a.display_eq(b),
        _ => false,
    }
}

pub fn current_process_memory() -> MemoryStats {
    unsafe { query_handle(GetCurrentProcess()).unwrap_or_default() }
}

pub fn process_memory_by_pid(pid: u32) -> Option<MemoryStats> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .ok()?;
        let stats = query_handle(handle);
        let _ = CloseHandle(handle);
        stats
    }
}

unsafe fn query_handle(handle: windows::Win32::Foundation::HANDLE) -> Option<MemoryStats> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            handle,
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
            counters.cb,
        )
    };
    if ok.as_bool() {
        const MB: f32 = 1024.0 * 1024.0;
        Some(MemoryStats {
            working_set_mb: counters.WorkingSetSize as f32 / MB,
            private_mb: counters.PrivateUsage as f32 / MB,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_eq_matches_two_decimal_place_rounding_boundaries() {
        let a = MemoryStats {
            working_set_mb: 12.341,
            private_mb: 5.674,
        };
        let b = MemoryStats {
            working_set_mb: 12.344,
            private_mb: 5.672,
        };
        assert!(a.display_eq(b));

        // Crossing 0.005 boundary changes displayed "{:.2} MB" value (12.34 -> 12.35).
        let c = MemoryStats {
            working_set_mb: 12.346,
            private_mb: 5.674,
        };
        assert!(!a.display_eq(c));

        let d = MemoryStats {
            working_set_mb: 12.341,
            private_mb: 5.676,
        };
        assert!(!a.display_eq(d));
    }

    #[test]
    fn pair_display_eq_detects_none_some_transitions_and_unchanged_pairs() {
        let self_a = MemoryStats {
            working_set_mb: 10.001,
            private_mb: 2.501,
        };
        let self_b = MemoryStats {
            working_set_mb: 10.004,
            private_mb: 2.504,
        };
        let worker = MemoryStats {
            working_set_mb: 6.421,
            private_mb: 1.181,
        };

        assert!(memory_stats_pair_display_eq(self_a, None, self_b, None));
        assert!(!memory_stats_pair_display_eq(
            self_a,
            None,
            self_b,
            Some(worker)
        ));
        assert!(!memory_stats_pair_display_eq(
            self_a,
            Some(worker),
            self_b,
            None
        ));
        assert!(memory_stats_pair_display_eq(
            self_a,
            Some(worker),
            self_b,
            Some(MemoryStats {
                working_set_mb: 6.424,
                private_mb: 1.184,
            })
        ));
        assert!(!memory_stats_pair_display_eq(
            self_a,
            Some(worker),
            self_b,
            Some(MemoryStats {
                working_set_mb: 6.426,
                private_mb: 1.181,
            })
        ));
    }
}
