// SPDX-License-Identifier: GPL-2.0-only

//! Minimal no_std runtime for SpellX userspace programs.

#![no_std]

#[path = "../../../src/user_abi.rs"]
pub mod abi;

#[cfg(target_arch = "aarch64")]
unsafe fn syscall6(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (u64, u64) {
    let mut ret0 = a0;
    let mut ret1 = a1;
    // SAFETY: svc #0 enters the kernel with the ABI syscall number in x8 and arguments in x0-x5.
    unsafe {
        core::arch::asm!(
            "svc #0",
            inout("x8") number => _,
            inout("x0") a0 => ret0,
            inout("x1") a1 => ret1,
            inout("x2") a2 => _,
            inout("x3") a3 => _,
            inout("x4") a4 => _,
            inout("x5") a5 => _,
            options(nostack),
        );
    }
    (ret0, ret1)
}

#[cfg(target_arch = "riscv64")]
unsafe fn syscall6(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (u64, u64) {
    let mut ret0 = a0;
    let mut ret1 = a1;
    // SAFETY: ecall enters the kernel with the ABI syscall number in a7 and arguments in a0-a5.
    unsafe {
        core::arch::asm!(
            "ecall",
            inout("a7") number => _,
            inout("a0") a0 => ret0,
            inout("a1") a1 => ret1,
            inout("a2") a2 => _,
            inout("a3") a3 => _,
            inout("a4") a4 => _,
            inout("a5") a5 => _,
            options(nostack),
        );
    }
    (ret0, ret1)
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
compile_error!("unsupported SpellX userspace architecture");

pub fn syscall_raw(
    number: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> (i64, u64) {
    // SAFETY: the wrapper preserves the syscall calling convention for the target.
    let (first, second) = unsafe { syscall6(number, a0, a1, a2, a3, a4, a5) };
    (first as i64, second)
}

fn result(first: i64) -> Result<u64, i64> {
    if first < 0 {
        Err(first)
    } else {
        Ok(first as u64)
    }
}

pub fn exit(code: i64) -> ! {
    let _ = syscall_raw(abi::SYSCALL_EXIT, code as u64, 0, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

pub fn channel_create() -> Result<(u64, u64), i64> {
    let (first, second) = syscall_raw(abi::SYSCALL_CHANNEL_CREATE, 0, 0, 0, 0, 0, 0);
    let handle = result(first)?;
    Ok((handle, second))
}

pub fn channel_write(channel: u64, data: &[u8], handles: &[u64]) -> Result<usize, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_CHANNEL_WRITE,
        channel,
        data.as_ptr() as u64,
        data.len() as u64,
        handles.as_ptr() as u64,
        handles.len() as u64,
        0,
    );
    Ok(result(first)? as usize)
}

pub fn channel_read(
    channel: u64,
    buffer: &mut [u8],
    handles_out: &mut [u64],
) -> Result<(usize, usize), i64> {
    let (first, second) = syscall_raw(
        abi::SYSCALL_CHANNEL_READ,
        channel,
        buffer.as_mut_ptr() as u64,
        buffer.len() as u64,
        handles_out.as_mut_ptr() as u64,
        handles_out.len() as u64,
        0,
    );
    let bytes = result(first)? as usize;
    Ok((bytes, second as usize))
}

pub fn handle_duplicate(handle: u64, rights: u32) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_HANDLE_DUPLICATE,
        handle,
        rights as u64,
        0,
        0,
        0,
        0,
    );
    result(first)
}

pub fn handle_close(handle: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_HANDLE_CLOSE, handle, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn handle_rights(handle: u64) -> Result<u32, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_HANDLE_RIGHTS, handle, 0, 0, 0, 0, 0);
    result(first).map(|value| value as u32)
}

pub fn memory_create(size: usize) -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_MEMORY_CREATE, size as u64, 0, 0, 0, 0, 0);
    result(first)
}

pub fn memory_map(handle: u64) -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_MEMORY_MAP, handle, 0, 0, 0, 0, 0);
    result(first)
}

pub fn ring_enter(handle: u64, min_complete: u64) -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_RING_ENTER, handle, min_complete, 0, 0, 0, 0);
    result(first)
}

pub fn event_create() -> Result<u64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_CREATE, 0, 0, 0, 0, 0, 0);
    result(first)
}

pub fn event_wait(handle: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_WAIT, handle, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn event_signal(handle: u64) -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_EVENT_SIGNAL, handle, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn spawn(image: u64, handles: &[u64], arg: u64) -> Result<u64, i64> {
    let (first, _) = syscall_raw(
        abi::SYSCALL_SPAWN,
        image,
        handles.as_ptr() as u64,
        handles.len() as u64,
        arg,
        0,
        0,
    );
    result(first)
}

pub fn process_wait(handle: u64) -> Result<i64, i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_PROCESS_WAIT, handle, 0, 0, 0, 0, 0);
    Ok(result(first)? as i64)
}

pub fn yield_now() -> Result<(), i64> {
    let (first, _) = syscall_raw(abi::SYSCALL_YIELD, 0, 0, 0, 0, 0, 0);
    result(first).map(|_| ())
}

pub fn log_line(log_channel: u64, message: &[u8]) -> Result<usize, i64> {
    channel_write(log_channel, message, &[])
}

pub struct Ring {
    handle: u64,
    address: usize,
}

impl Ring {
    pub fn new(handle: u64, address: u64, len: usize) -> Option<Self> {
        if len < abi::RING_SIZE {
            return None;
        }
        Some(Self {
            handle,
            address: address as usize,
        })
    }

    fn memory(&mut self) -> &mut [u8] {
        // SAFETY: the caller mapped a writable region of at least RING_SIZE bytes.
        unsafe { core::slice::from_raw_parts_mut(self.address as *mut u8, abi::RING_SIZE) }
    }

    pub fn init(&mut self) -> bool {
        abi::ring_init(self.memory())
    }

    pub fn push_read(
        &mut self,
        id: u64,
        channel_handle: u64,
        buffer_ptr: u64,
        buffer_len: u64,
    ) -> bool {
        let submission = abi::Submission {
            id,
            opcode: abi::RING_OP_CHANNEL_READ,
            flags: 0,
            channel: channel_handle,
            buffer: buffer_ptr,
            length: buffer_len,
            reserved: 0,
        };
        abi::ring_push_submission(self.memory(), submission)
    }

    pub fn push_write(
        &mut self,
        id: u64,
        channel_handle: u64,
        buffer_ptr: u64,
        buffer_len: u64,
        handles_ptr: u64,
        handle_count: u32,
    ) -> bool {
        let submission = abi::Submission {
            id,
            opcode: abi::RING_OP_CHANNEL_WRITE,
            flags: handle_count,
            channel: channel_handle,
            buffer: buffer_ptr,
            length: buffer_len,
            reserved: handles_ptr,
        };
        abi::ring_push_submission(self.memory(), submission)
    }

    pub fn push_raw(&mut self, submission: abi::Submission) -> bool {
        abi::ring_push_submission(self.memory(), submission)
    }

    pub fn enter(&mut self, min_complete: u64) -> Result<u64, i64> {
        ring_enter(self.handle, min_complete)
    }

    pub fn pop_completion(&mut self) -> Option<abi::Completion> {
        abi::ring_pop_completion(self.memory())
    }
}

pub fn trigger_user_fault() -> ! {
    let pointer = 0x1000 as *const u64;
    // SAFETY: the address is intentionally unmapped to trigger a user fault.
    let _ = unsafe { core::ptr::read_volatile(pointer) };
    exit(2)
}

#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text.entry")]
        pub extern "C" fn _start(arg: u64) -> ! {
            $main(arg)
        }

        #[panic_handler]
        fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
            $crate::exit(2)
        }
    };
}
