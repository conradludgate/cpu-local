//! Read the CPU hint from glibc's existing registration. This module never
//! registers an area, starts a critical section or writes to thread storage.

// SAFETY: glibc <sys/rseq.h> declares these read-only ABI symbols as
// const ptrdiff_t and const unsigned int. On Linux x86-64 LP64 those are
// isize and u32. They are initialized by the loader before user code runs.
// https://sourceware.org/glibc/manual/2.44/html_node/Restartable-Sequences.html
unsafe extern "C" {
    safe static __rseq_offset: isize;
    safe static __rseq_size: u32;
}

#[inline]
pub(super) fn current_cpu() -> Option<u32> {
    if __rseq_size < 8 {
        return None;
    }

    let id: i32;
    // SAFETY: The Linux x86-64 glibc thread pointer is the FS base, and
    // __rseq_offset locates this thread's area relative to it. The size
    // check covers bytes 4..8, the aligned u32 cpu_id in <linux/rseq.h>.
    // The ABI permits a single aligned load while the kernel updates it.
    // MOV reads only those four bytes, initializes the output and changes
    // neither flags nor stack. No TLS address or reference escapes. The
    // result may immediately be stale, so it only selects a shared slot.
    unsafe {
        std::arch::asm!(
            "mov {id:e}, dword ptr fs:[{offset} + 4]",
            id = out(reg) id,
            offset = in(reg) __rseq_offset,
            options(nostack, readonly, preserves_flags),
        );
    }
    // Both uninitialized and registration-failed markers are negative.
    u32::try_from(id).ok()
}
