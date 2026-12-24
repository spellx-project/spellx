// SPDX-License-Identifier: GPL-2.0-only

/// The polynomial of the partition table and of most file formats.
pub(crate) static IEEE: Table = table(0xedb8_8320);
/// The polynomial of EROFS and of newer formats.
pub(crate) static CASTAGNOLI: Table = table(0x82f6_3b78);

pub(crate) type Table = [u32; 256];

#[allow(clippy::indexing_slicing)] // Evaluated while compiling.
/// Takes the reversed form of the polynomial.
const fn table(polynomial: u32) -> Table {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < table.len() {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 0 {
                value >> 1
            } else {
                value >> 1 ^ polynomial
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

#[derive(Clone, Copy)]
pub(crate) struct Crc32 {
    table: &'static Table,
    value: u32,
}

impl Crc32 {
    pub(crate) fn new(table: &'static Table) -> Self {
        Self {
            table,
            value: u32::MAX,
        }
    }

    pub(crate) fn update(self, bytes: &[u8]) -> Self {
        let value = bytes.iter().fold(self.value, |value, byte| {
            let index = usize::from(value as u8 ^ byte);
            value >> 8 ^ self.table.get(index).copied().unwrap_or(0)
        });
        Self { value, ..self }
    }

    pub(crate) fn finish(self) -> u32 {
        !self.value
    }
}

#[cfg(test)]
mod tests {
    use super::{Crc32, CASTAGNOLI, IEEE};

    #[test]
    fn the_check_values_of_the_algorithms_match() {
        assert_eq!(Crc32::new(&IEEE).update(b"123456789").finish(), 0xcbf4_3926);
        assert_eq!(
            Crc32::new(&IEEE).update(b"1234").update(b"56789").finish(),
            0xcbf4_3926
        );
        assert_eq!(Crc32::new(&IEEE).finish(), 0);
        assert_eq!(
            Crc32::new(&CASTAGNOLI).update(b"123456789").finish(),
            0xe306_9283
        );
    }
}
