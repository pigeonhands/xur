//! Marshalling and guarded memory access, on values and buffers made here.

use super::*;

/// A stand-in object type for marshalling tests.
#[derive(facet::Facet, Clone, Copy)]
#[facet(opaque)]
struct TestObject(usize);

impl ObjAddr for TestObject {
    fn addr(&self) -> usize {
        self.0
    }

    fn at(address: usize) -> Self {
        Self(address)
    }
}

#[test]
fn an_integer_argument_keeps_its_64_bits() {
    let slots = marshal_int_args::<TestObject>(&[
        Value::int(-1),
        Value::Int(u64::MAX.into()),
        Value::Bool(true),
        Value::Unit,
    ])
    .unwrap();
    assert_eq!(slots, [u64::MAX, u64::MAX, 1, 0]);
}

#[cfg(all(feature = "hao-runtime", feature = "mono"))]
#[test]
fn a_native_value_of_another_type_is_an_error_not_a_null_argument() {
    use crate::stub::coreclr::ManagedObject;
    use crate::stub::mono::MonoObject;
    use crate::stub::native_hook::test_scripts::load;
    use xur_runtime::convert::into_value;

    // Using the modules registers their types, so the object below is a
    // native value of its own type.
    let vm = load(
        "use std::stub::coreclr;\nuse std::stub::mono;\nfn main() { let _ = (coreclr::null(), mono::null()); }",
    );
    let handle = vm.shared_handle();
    let buffer = [0u8; 16];
    let object = MonoObject::at(buffer.as_ptr() as usize);
    let value = into_value(&handle, object).unwrap();

    // Its own frontend passes the object's address.
    let slots = marshal_int_args::<MonoObject>(std::slice::from_ref(&value)).unwrap();
    assert_eq!(slots, [buffer.as_ptr() as u64]);
    // The other frontend's call refuses it.
    let error = marshal_int_args::<ManagedObject>(std::slice::from_ref(&value)).unwrap_err();
    assert!(
        error.message().contains("not a managed object"),
        "{}",
        error.message()
    );
}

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
