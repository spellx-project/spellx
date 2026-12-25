// SPDX-License-Identifier: GPL-2.0-only

//! What takes the place of `lock_order` in builds that do not check locks.

use core::panic::Location;

pub(crate) struct Class;

impl Class {
    pub(crate) const fn new() -> Self {
        Self
    }
}

pub(crate) fn before_lock(_: &Class, _waits: bool) {}

pub(crate) fn after_unlock(_: &Class) {}

#[cfg(target_os = "none")]
pub(crate) fn in_handler(handler: impl FnOnce()) {
    handler();
}

pub(crate) fn seen() -> (usize, usize, bool) {
    (0, 0, true)
}

pub(crate) fn held(_: usize) -> impl Iterator<Item = &'static Location<'static>> {
    core::iter::empty()
}
