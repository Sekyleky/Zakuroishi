#[inline(always)]
pub const fn bits(value: u32, lo: u32, hi: u32) -> u32 {
    (value >> lo) & ((1u32 << (hi - lo + 1)).wrapping_sub(1))
}

#[inline(always)]
pub const fn bit(value: u32, n: u32) -> bool {
    (value >> n) & 1 != 0
}

#[inline(always)]
pub const fn sign_extend(value: u32, n: u32) -> i32 {
    let shift = 32 - n;
    ((value << shift) as i32) >> shift
}

#[inline(always)]
pub const fn ror32(value: u32, amount: u32) -> u32 {
    value.rotate_right(amount & 31)
}

#[inline(always)]
pub const fn align_up(value: u32, align: u32) -> u32 {
    (value + align - 1) & !(align - 1)
}

#[inline(always)]
pub const fn align_down(value: u32, align: u32) -> u32 {
    value & !(align - 1)
}
