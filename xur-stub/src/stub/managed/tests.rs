//! Guarded memory access, on buffers made here.

use super::*;

#[test]
fn a_read_is_bounded_and_checked_before_it_is_made() {
    let buffer: Vec<u8> = (0..32).collect();
    let base = buffer.as_ptr() as usize;
    assert_eq!(read_bytes_at(base, 4, 3).unwrap(), [4, 5, 6]);

    // A count a script got wrong is refused before anything is allocated.
    assert!(read_bytes_at(base, 0, -1).is_err());
    assert!(read_bytes_at(base, 0, i64::MAX).is_err());
    assert!(byte_count(MAX_READ_BYTES as i64).is_ok());
    assert!(byte_count(MAX_READ_BYTES as i64 + 1).is_err());

    // An address that is not mapped is an error, not a fault.
    assert!(read_bytes_at(8, 0, 16).is_err());
    assert!(!readable(8, 1));
    assert!(readable(base, buffer.len()));
    // An offset that leaves the address space is an error too.
    assert!(read_i32_at(usize::MAX - 2, 16).is_err());
    assert!(read_i64_at(16, -32).is_err());
}

#[test]
fn a_32_bit_write_takes_any_32_bit_value_and_refuses_the_rest() {
    let mut buffer = [0u8; 8];
    let base = buffer.as_mut_ptr() as usize;
    write_i32_at(base, 0, -7).unwrap();
    assert_eq!(read_i32_at(base, 0).unwrap(), -7);
    // An unsigned 32-bit value is stored as its bits.
    write_i32_at(base, 4, 0xffff_ffff).unwrap();
    assert_eq!(read_i32_at(base, 4).unwrap(), -1);

    let error = write_i32_at(base, 0, 1 << 40).unwrap_err();
    assert!(error.to_string().contains("32-bit"), "{error}");
    // The refused write left the field as it was.
    assert_eq!(read_i32_at(base, 0).unwrap(), -7);
}
