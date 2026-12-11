//! Accelerate the shared cache's generic limb-array modular power on macOS.
//! Other reduction functions may use a different representation.
use crate::{
    machine::{Machine, reg},
    macho,
};
use icicle_vm::cpu::mem::perm;
use std::ffi::c_void;

type BigNum = *mut c_void;
unsafe extern "C" {
    fn CCBigNumFromData(status: *mut i32, bytes: *const u8, len: usize) -> BigNum;
    fn CCCreateBigNum(status: *mut i32) -> BigNum;
    fn CCBigNumModExp(result: BigNum, base: BigNum, exponent: BigNum, modulus: BigNum) -> i32;
    fn CCBigNumByteCount(n: BigNum) -> usize;
    fn CCBigNumToData(status: *mut i32, n: BigNum, bytes: *mut u8) -> usize;
    fn CCBigNumFree(n: BigNum);
}
struct Number(BigNum);
impl Drop for Number {
    fn drop(&mut self) {
        unsafe { CCBigNumFree(self.0) }
    }
}
impl Number {
    fn new(bytes: Option<&[u8]>) -> Option<Self> {
        let mut status = 0;
        let ptr = unsafe {
            match bytes {
                Some(b) => CCBigNumFromData(&mut status, b.as_ptr(), b.len()),
                None => CCCreateBigNum(&mut status),
            }
        };
        let value = (!ptr.is_null()).then(|| Self(ptr))?;
        (status == 0).then_some(value)
    }
}
fn power(mut base: Vec<u8>, mut exponent: Vec<u8>, mut modulus: Vec<u8>) -> Option<Vec<u8>> {
    let mut output = vec![0; modulus.len()];
    // The firmware's zero-exponent branch returns integer one directly.
    if exponent.iter().all(|&b| b == 0) {
        output[0] = 1;
        return Some(output);
    }
    if modulus[0] & 1 == 0 {
        return None;
    }
    if modulus[0] == 1 && modulus[1..].iter().all(|&b| b == 0) {
        return Some(output);
    }
    base.reverse();
    exponent.reverse();
    modulus.reverse();
    let b = Number::new(Some(&base))?;
    let e = Number::new(Some(&exponent))?;
    let m = Number::new(Some(&modulus))?;
    let r = Number::new(None)?;
    unsafe {
        if CCBigNumModExp(r.0, b.0, e.0, m.0) != 0 {
            return None;
        }
        let count = CCBigNumByteCount(r.0);
        if count > output.len() {
            return None;
        }
        if count != 0 {
            let mut status = 0;
            if CCBigNumToData(&mut status, r.0, output.as_mut_ptr()) != count || status != 0 {
                return None;
            }
            output[..count].reverse();
        }
    }
    Some(output)
}
/// On errors leave the guest registers and memory intact for the original function.
pub fn execute(machine: &mut Machine, generic_reducer: u32) -> Option<()> {
    let [zp, dest, base, exp] = [0, 1, 2, 3].map(|r| reg(&machine.vm.cpu, r));
    let n = machine.u32(zp).ok()?;
    if !(1..=128).contains(&n) || machine.u32(zp.checked_add(4)?).ok()? != generic_reducer {
        return None;
    }
    let len = n * 4;
    let modulus = zp.checked_add(8)?;
    let end = dest.checked_add(len)?;
    for (start, count) in [(zp, 8 + 2 * len + 4), (exp, len), (base, len)] {
        let input_end = start.checked_add(count)?;
        if dest < input_end
            && start < end
            && !(start == base && dest == base && start != exp && start != zp)
        {
            return None;
        }
    }
    if [dest, base, exp, zp].iter().any(|a| a % 4 != 0)
        || !machine
            .vm
            .cpu
            .mem
            .is_regular_region(dest.into(), len.into())
    {
        return None;
    }
    if (dest..end).any(|p| machine.vm.cpu.mem.get_perm(p.into()) & perm::WRITE == 0) {
        return None;
    }
    let m = machine.read(modulus, len as usize).ok()?;
    if m.iter().all(|&b| b == 0) {
        return None;
    }
    let b = machine.read(base, len as usize).ok()?;
    let e = machine.read(exp, len as usize).ok()?;
    let result = power(b, e, m)?;
    macho::copy_in(&mut machine.vm.cpu, dest, &result, perm::WRITE).ok()?;
    #[cfg(test)]
    NATIVE_CALLS.set(NATIVE_CALLS.get() + 1);
    Some(())
}
#[cfg(test)]
thread_local! {static NATIVE_CALLS: std::cell::Cell<u32> = const {std::cell::Cell::new(0)};}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::Pack;
    use std::path::Path;
    #[test]
    fn padded_little_endian_results_and_zero_exponents() {
        for (base, exp, modulus, expected) in [
            (3u32, 5u32, 17u32, 5u32),
            (99, 0, 1, 1),
            (17, 1, 17, 0),
            (25, 3, 7, 1),
            (256, 1, 65537, 256),
        ] {
            let data = |v: u32| v.to_le_bytes().to_vec();
            assert_eq!(
                power(data(base), data(exp), data(modulus)),
                Some(data(expected))
            );
        }
    }
    #[test]
    #[ignore = "requires the N94 firmware shared cache"]
    fn compares_with_original_firmware_modular_power() -> anyhow::Result<()> {
        let pack = std::env::var_os("ARMV7_PACK").expect("ARMV7_PACK for firmware comparison");
        let spec = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
        let mut pack = Pack::open(Path::new(&pack))?;
        let path = "/power-oracle";
        let file = pack.create(path, "f", 0o755).unwrap();
        let probe =
            std::fs::read(std::env::var_os("ARMV7_POWER_PROBE").expect("firmware oracle Mach-O"))?;
        pack.write_node(&file, 0, &probe)?;
        let mut m = Box::new(Machine::new(pack, &spec, path, true)?);
        NATIVE_CALLS.set(0);
        m.run(2_000_000_000, &Default::default(), |_| {})?;
        assert_eq!(m.exit_code, Some(0));
        assert_eq!(NATIVE_CALLS.get(), 35);
        Ok(())
    }
}
