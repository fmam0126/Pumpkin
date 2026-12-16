//! Inflate the two sections of our own embedded Wii build before libogc starts.
#![no_std]

use core::{panic::PanicInfo, slice};
use miniz_oxide::inflate::decompress_slice_iter_to_slice;

unsafe extern "C" {
    fn sync_code(start: *mut u8, len: usize);
}

#[panic_handler]
fn panic(_: &PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

fn section<'a>(input: &'a [u8], output: &mut [u8]) -> Option<&'a [u8]> {
    let (header, bytes) = input.split_at_checked(8)?;
    let length = u32::from_be_bytes(header[..4].try_into().ok()?) as usize;
    let packed = u32::from_be_bytes(header[4..].try_into().ok()?) as usize;
    let (deflated, rest) = bytes.split_at_checked(packed)?;
    let dest = output.get_mut(..length)?;
    let written =
        decompress_slice_iter_to_slice(dest, core::iter::once(deflated), true, false).ok()?;
    if written != length || length == 0 {
        return None;
    }
    // SAFETY: both destinations begin on cache line boundaries and the last
    // cache line lies within the reserved output region.
    unsafe { sync_code(dest.as_mut_ptr(), length) };
    Some(rest)
}

/// # Safety
/// The first stage moves this routine, its stack and the compressed input
/// above both destinations. No other code can access them until handoff.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn unpack(input: *const u8, len: usize) -> bool {
    // SAFETY: the linker assertions and pack.py enforce these disjoint ranges.
    let bytes = unsafe { slice::from_raw_parts(input, len) };
    let text = unsafe { slice::from_raw_parts_mut(0x8000_3f00 as *mut u8, 0x0180_0000 - 0x3f00) };
    let data = unsafe { slice::from_raw_parts_mut(0x9000_2000 as *mut u8, 0x01c0_0000 - 0x2000) };
    section(bytes, text)
        .and_then(|remaining| section(remaining, data))
        .is_some_and(<[u8]>::is_empty)
}
