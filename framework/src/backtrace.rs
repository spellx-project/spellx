// SPDX-License-Identifier: GPL-2.0-only

//! The calls that led to a panic or a fault, with the names of the functions.
//!
//! The compiler keeps the frames of a stack in a list. Each has the address of the one
//! before it and the address to return to. A trap adds a frame of its own that leads to the
//! registers it saved, and the list goes on in the code that was interrupted.
//!
//! The names come from a list that `scripts/kernel-linker.sh` puts into the kernel. Code
//! that the compiler has merged into its caller shows under the name of the caller.

#![cfg_attr(not(target_os = "none"), allow(dead_code))]

use core::fmt::{self, Write};

/// A damaged list can lead in a circle.
const MAX_FRAMES: usize = 32;

/// What the kernel knows about its own memory.
trait Memory {
    /// Reads a word from a stack, or nothing if there is no stack at `address`.
    fn stack_word(&self, address: usize) -> Option<usize>;
    fn is_code(&self, address: usize) -> bool;
    /// Whether a call that returns to `address` was made by the code that handles traps.
    fn is_trap_entry(&self, address: usize) -> bool;
    /// The registers that a trap saved at `address`.
    fn saved(&self, address: usize) -> Option<Saved>;
    /// A line for each function: its address in 16 hexadecimal digits, a space and its name.
    /// The addresses grow.
    fn functions(&self) -> &[u8];
}

#[derive(Clone, Copy)]
struct Saved {
    pc: usize,
    return_address: usize,
    frame: usize,
    is_user: bool,
}

/// The function that contains `address`, and how far into it that is.
fn function_at(functions: &[u8], address: usize) -> Option<(&str, usize)> {
    let mut best = None;
    for line in functions.split(|byte| *byte == b'\n') {
        let Some((start, name)) = line
            .split_at_checked(16)
            .and_then(|(start, name)| Some((core::str::from_utf8(start).ok()?, name)))
        else {
            continue;
        };
        let Ok(start) = usize::from_str_radix(start, 16) else {
            continue;
        };
        let Some(offset) = address.checked_sub(start) else {
            break;
        };
        best = Some((name, offset));
    }
    let (name, offset) = best?;
    Some((core::str::from_utf8(name).ok()?.trim_start(), offset))
}

struct Printer<'a, M, W> {
    memory: &'a M,
    out: &'a mut W,
    left: usize,
}

impl<M: Memory, W: Write> Printer<'_, M, W> {
    /// `code` is an address in the function to name, `shown` the one to print.
    fn line(&mut self, code: usize, shown: usize) -> fmt::Result {
        self.left = self.left.saturating_sub(1);
        match function_at(self.memory.functions(), code) {
            Some((name, offset)) => {
                let offset = offset + (shown - code);
                writeln!(self.out, "  0x{shown:016x} {name}+0x{offset:x}")
            }
            None => writeln!(self.out, "  0x{shown:016x}"),
        }
    }

    /// A call can be the last instruction of a function, and it then returns to the next one.
    fn caller(&mut self, return_address: usize) -> fmt::Result {
        self.line(return_address.saturating_sub(1), return_address)
    }

    fn saved(&mut self, saved: Saved) -> fmt::Result {
        if !self.memory.is_code(saved.pc) {
            writeln!(self.out, "  0x{:016x}", saved.pc)?;
        } else {
            self.line(saved.pc, saved.pc)?;
        }
        // The caller is in this register too, unless the function has made a call since. Then
        // the register points into the function itself. It is the only place to find the
        // caller of a function without a frame, such as `memcpy`.
        let caller = saved.return_address;
        let start = |address| {
            function_at(self.memory.functions(), address).map(|(_, offset)| address - offset)
        };
        let has_frame = self
            .frame(saved.frame)
            .is_some_and(|(_, address)| address == caller);
        if self.memory.is_code(caller)
            && !has_frame
            && start(caller.saturating_sub(1)) != start(saved.pc)
        {
            self.caller(caller)?;
        }
        self.frames(saved.frame)
    }

    fn frames(&mut self, mut frame: usize) -> fmt::Result {
        while self.left > 0 {
            let Some((previous, return_address)) = self.frame(frame) else {
                break;
            };
            if !self.memory.is_code(return_address) {
                break;
            }
            if self.memory.is_trap_entry(return_address) {
                let Some(saved) = self.memory.saved(previous) else {
                    break;
                };
                if saved.is_user {
                    return writeln!(self.out, "  program at 0x{:016x}", saved.pc);
                }
                self.out.write_str("  interrupted:\n")?;
                return self.saved(saved);
            }
            self.caller(return_address)?;
            frame = previous;
        }
        Ok(())
    }

    fn frame(&self, frame: usize) -> Option<(usize, usize)> {
        // The frame pointer of RISC-V points behind the two words and not at them.
        let words = if cfg!(target_arch = "riscv64") {
            frame.checked_sub(16)?
        } else {
            frame
        };
        Some((
            self.memory.stack_word(words)?,
            self.memory.stack_word(words.checked_add(8)?)?,
        ))
    }
}

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub use kernel::write;
#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
pub(crate) use kernel::write_trap;

#[cfg(all(
    target_os = "none",
    any(target_arch = "aarch64", target_arch = "riscv64")
))]
mod kernel {
    use super::*;
    use crate::trap::TrapFrame;

    unsafe extern "C" {
        static __boot_text_start: u8;
        static __text_end: u8;
        static __symbols_start: u8;
        static __symbols_end: u8;
        fn spellx_vectors();
        fn spellx_restore_frame();
    }

    struct Kernel;

    impl Memory for Kernel {
        fn stack_word(&self, address: usize) -> Option<usize> {
            if !address.is_multiple_of(8) || !crate::mm::is_stack(address) {
                return None;
            }
            // SAFETY: the word is aligned and in mapped memory that has no registers of
            // devices. A volatile read tolerates another CPU writing to it.
            Some(unsafe { core::ptr::read_volatile(address as *const usize) })
        }

        fn is_code(&self, address: usize) -> bool {
            let start = core::ptr::addr_of!(__boot_text_start) as usize;
            let end = core::ptr::addr_of!(__text_end) as usize;
            (start..end).contains(&address)
        }

        fn is_trap_entry(&self, address: usize) -> bool {
            // The call is the last instruction before the second routine.
            (spellx_vectors as *const () as usize..=spellx_restore_frame as *const () as usize)
                .contains(&address)
        }

        fn saved(&self, address: usize) -> Option<Saved> {
            let last = address.checked_add(core::mem::size_of::<TrapFrame>() - 8)?;
            self.stack_word(address)?;
            self.stack_word(last)?;
            // SAFETY: the code that handles traps has put the frame there, and the function
            // that it called has not returned.
            Some(unsafe { &*(address as *const TrapFrame) }.into())
        }

        fn functions(&self) -> &[u8] {
            let start = core::ptr::addr_of!(__symbols_start);
            let len = core::ptr::addr_of!(__symbols_end) as usize - start as usize;
            // SAFETY: the linker script puts both symbols around the list, which is part of
            // the read-only data.
            unsafe { core::slice::from_raw_parts(start, len) }
        }
    }

    impl From<&TrapFrame> for Saved {
        fn from(frame: &TrapFrame) -> Self {
            Self {
                pc: frame.pc(),
                return_address: frame.return_address(),
                frame: frame.frame_pointer(),
                is_user: frame.is_user(),
            }
        }
    }

    fn print(
        out: &mut impl Write,
        body: impl FnOnce(&mut Printer<'_, Kernel, &mut dyn Write>) -> fmt::Result,
    ) {
        let mut out: &mut dyn Write = out;
        let _ = out.write_str("backtrace:\n");
        let _ = body(&mut Printer {
            memory: &Kernel,
            out: &mut out,
            left: MAX_FRAMES,
        });
    }

    /// The calls that led to the caller.
    #[inline(always)]
    pub fn write(out: &mut impl Write) {
        let frame = crate::arch::frame_pointer();
        print(out, |printer| printer.frames(frame));
    }

    /// The place of a trap in the kernel, and the calls that led to it.
    pub(crate) fn write_trap(out: &mut impl Write, frame: &TrapFrame) {
        print(out, |printer| printer.saved(frame.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::string::String;

    const FUNCTIONS: &[u8] = b"0000000000001000 entry\n\
        0000000000001100 <a::B as c::D>::run::{closure#0}\n\
        0000000000001200 leaf\n";

    #[derive(Default)]
    struct Fake {
        words: BTreeMap<usize, usize>,
        saved: BTreeMap<usize, Saved>,
    }

    impl Fake {
        fn frame(mut self, frame: usize, previous: usize, return_address: usize) -> Self {
            self.words.insert(frame, previous);
            self.words.insert(frame + 8, return_address);
            self
        }

        fn trap(mut self, address: usize, saved: Saved) -> Self {
            self.saved.insert(address, saved);
            self
        }

        fn print(
            &self,
            body: impl FnOnce(&mut Printer<'_, Fake, String>) -> fmt::Result,
        ) -> String {
            let mut text = String::new();
            body(&mut Printer {
                memory: self,
                out: &mut text,
                left: MAX_FRAMES,
            })
            .unwrap();
            text
        }
    }

    impl Memory for Fake {
        fn stack_word(&self, address: usize) -> Option<usize> {
            self.words.get(&address).copied()
        }

        fn is_code(&self, address: usize) -> bool {
            (0x1000..0x2000).contains(&address)
        }

        fn is_trap_entry(&self, address: usize) -> bool {
            (0x1f00..0x2000).contains(&address)
        }

        fn saved(&self, address: usize) -> Option<Saved> {
            self.saved.get(&address).copied()
        }

        fn functions(&self) -> &[u8] {
            FUNCTIONS
        }
    }

    #[test]
    fn names_the_function_around_an_address() {
        assert_eq!(function_at(FUNCTIONS, 0xfff), None);
        assert_eq!(function_at(FUNCTIONS, 0x1000), Some(("entry", 0)));
        assert_eq!(function_at(FUNCTIONS, 0x10ff), Some(("entry", 0xff)));
        assert_eq!(
            function_at(FUNCTIONS, 0x1104),
            Some(("<a::B as c::D>::run::{closure#0}", 4))
        );
        assert_eq!(function_at(FUNCTIONS, 0x9000), Some(("leaf", 0x7e00)));
        assert_eq!(function_at(b"", 0x1000), None);
    }

    #[test]
    fn follows_the_frames_to_the_first_one() {
        let fake = Fake::default()
            .frame(0x100, 0x200, 0x1110)
            // The call is the last instruction of `entry`.
            .frame(0x200, 0x300, 0x1100)
            .frame(0x300, 0, 0);
        assert_eq!(
            fake.print(|printer| printer.frames(0x100)),
            "  0x0000000000001110 <a::B as c::D>::run::{closure#0}+0x10\n  \
             0x0000000000001100 entry+0x100\n"
        );
    }

    #[test]
    fn stops_in_a_circle_and_at_a_bad_address() {
        let circle = Fake::default().frame(0x100, 0x100, 0x1004);
        let text = circle.print(|printer| printer.frames(0x100));
        assert_eq!(text.lines().count(), MAX_FRAMES);
        assert_eq!(circle.print(|printer| printer.frames(0x101)), "");
        let no_code = Fake::default().frame(0x100, 0x200, 0x4000);
        assert_eq!(no_code.print(|printer| printer.frames(0x100)), "");
    }

    #[test]
    fn goes_on_behind_an_interrupt() {
        let fake = Fake::default()
            .frame(0x100, 0x800, 0x1f10)
            .trap(
                0x800,
                Saved {
                    pc: 0x1204,
                    return_address: 0x1108,
                    frame: 0x200,
                    is_user: false,
                },
            )
            .frame(0x200, 0, 0x1008);
        assert_eq!(
            fake.print(|printer| printer.frames(0x100)),
            "  interrupted:\n  \
             0x0000000000001204 leaf+0x4\n  \
             0x0000000000001108 <a::B as c::D>::run::{closure#0}+0x8\n  \
             0x0000000000001008 entry+0x8\n"
        );
    }

    #[test]
    fn leaves_out_a_return_address_in_the_function_itself() {
        let fake = Fake::default().frame(0x200, 0, 0x1008);
        let saved = Saved {
            pc: 0x1120,
            return_address: 0x1110,
            frame: 0x200,
            is_user: false,
        };
        assert_eq!(
            fake.print(|printer| printer.saved(saved)),
            "  0x0000000000001120 <a::B as c::D>::run::{closure#0}+0x20\n  \
             0x0000000000001008 entry+0x8\n"
        );
    }

    #[test]
    fn names_a_caller_once() {
        let fake = Fake::default().frame(0x200, 0, 0x1008);
        let saved = Saved {
            pc: 0x1204,
            return_address: 0x1008,
            frame: 0x200,
            is_user: false,
        };
        assert_eq!(
            fake.print(|printer| printer.saved(saved)),
            "  0x0000000000001204 leaf+0x4\n  0x0000000000001008 entry+0x8\n"
        );
    }

    #[test]
    fn stops_at_the_program_that_called() {
        let saved = Saved {
            pc: 0x40_0000,
            return_address: 0x1000,
            frame: 0x100,
            is_user: true,
        };
        let fake = Fake::default()
            .frame(0x100, 0x800, 0x1f10)
            .trap(0x800, saved);
        assert_eq!(
            fake.print(|printer| printer.frames(0x100)),
            "  program at 0x0000000000400000\n"
        );
    }
}
