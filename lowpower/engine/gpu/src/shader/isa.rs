#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    Add,
    Dp3,
    Dp4,
    Dph,
    Dst,
    Ex2,
    Lg2,
    LitP,
    Mul,
    Sge,
    Slt,
    Flr,
    Max,
    Min,
    Rcp,
    Rsq,
    Mova,
    Mov,
    DphI,
    DstI,
    SgeI,
    SltI,
    Break,
    Nop,
    End,
    BreakC,
    Call,
    CallC,
    CallU,
    IfU,
    IfC,
    Loop,
    Emit,
    SetEmit,
    JmpC,
    JmpU,
    Cmp,
    MadI,
    Mad,
    Unknown(u8),
}

impl OpCode {
    pub fn writes(self) -> bool {
        matches!(
            self,
            OpCode::Add
                | OpCode::Dp3
                | OpCode::Dp4
                | OpCode::Dph
                | OpCode::Dst
                | OpCode::Ex2
                | OpCode::Lg2
                | OpCode::LitP
                | OpCode::Mul
                | OpCode::Sge
                | OpCode::Slt
                | OpCode::Flr
                | OpCode::Max
                | OpCode::Min
                | OpCode::Rcp
                | OpCode::Rsq
                | OpCode::Mov
                | OpCode::DphI
                | OpCode::DstI
                | OpCode::SgeI
                | OpCode::SltI
                | OpCode::Mad
                | OpCode::MadI
        )
    }

    pub fn is_inverted(self) -> bool {
        matches!(self, OpCode::DphI | OpCode::DstI | OpCode::SgeI | OpCode::SltI)
    }

    fn from_raw(value: u8) -> OpCode {
        match value {
            0x00 => OpCode::Add,
            0x01 => OpCode::Dp3,
            0x02 => OpCode::Dp4,
            0x03 => OpCode::Dph,
            0x04 => OpCode::Dst,
            0x05 => OpCode::Ex2,
            0x06 => OpCode::Lg2,
            0x07 => OpCode::LitP,
            0x08 => OpCode::Mul,
            0x09 => OpCode::Sge,
            0x0A => OpCode::Slt,
            0x0B => OpCode::Flr,
            0x0C => OpCode::Max,
            0x0D => OpCode::Min,
            0x0E => OpCode::Rcp,
            0x0F => OpCode::Rsq,
            0x12 => OpCode::Mova,
            0x13 => OpCode::Mov,
            0x18 => OpCode::DphI,
            0x19 => OpCode::DstI,
            0x1A => OpCode::SgeI,
            0x1B => OpCode::SltI,
            0x20 => OpCode::Break,
            0x21 => OpCode::Nop,
            0x22 => OpCode::End,
            0x23 => OpCode::BreakC,
            0x24 => OpCode::Call,
            0x25 => OpCode::CallC,
            0x26 => OpCode::CallU,
            0x27 => OpCode::IfU,
            0x28 => OpCode::IfC,
            0x29 => OpCode::Loop,
            0x2A => OpCode::Emit,
            0x2B => OpCode::SetEmit,
            0x2C => OpCode::JmpC,
            0x2D => OpCode::JmpU,
            0x2E..=0x2F => OpCode::Cmp,
            0x30..=0x37 => OpCode::MadI,
            0x38..=0x3F => OpCode::Mad,
            other => OpCode::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Instruction(pub u32);

impl Instruction {
    pub fn opcode(self) -> OpCode {
        OpCode::from_raw((self.0 >> 26) as u8)
    }

    pub fn descriptor_index(self) -> u32 {
        self.0 & 0x7F
    }

    pub fn sources(self) -> (u32, u32) {
        if self.opcode().is_inverted() {
            ((self.0 >> 14) & 0x1F, (self.0 >> 7) & 0x7F)
        } else {
            ((self.0 >> 12) & 0x7F, (self.0 >> 7) & 0x1F)
        }
    }

    pub fn address_register_index(self) -> u32 {
        (self.0 >> 19) & 0x3
    }

    pub fn destination(self) -> u32 {
        (self.0 >> 21) & 0x1F
    }

    pub fn mad_descriptor_index(self) -> u32 {
        self.0 & 0x1F
    }

    pub fn mad_sources(self) -> (u32, u32, u32) {
        let src1 = (self.0 >> 17) & 0x1F;
        if self.opcode() == OpCode::MadI {
            (src1, (self.0 >> 12) & 0x1F, (self.0 >> 5) & 0x7F)
        } else {
            (src1, (self.0 >> 10) & 0x7F, (self.0 >> 5) & 0x1F)
        }
    }

    pub fn mad_address_register_index(self) -> u32 {
        (self.0 >> 22) & 0x3
    }

    pub fn mad_destination(self) -> u32 {
        (self.0 >> 24) & 0x1F
    }

    pub fn emit_vertex(self) -> usize {
        ((self.0 >> 24) & 0x3) as usize
    }

    pub fn emit_primitive(self) -> bool {
        (self.0 >> 23) & 1 != 0
    }

    pub fn flow_target(self) -> (u32, u32) {
        (((self.0 >> 10) & 0xFFF), self.0 & 0xFF)
    }

    pub fn bool_index(self) -> u32 {
        (self.0 >> 22) & 0xF
    }

    pub fn integer_index(self) -> u32 {
        (self.0 >> 22) & 0x3
    }

    pub fn raw_condition(self) -> u32 {
        (self.0 >> 22) & 0x3
    }

    pub fn condition_op(self) -> u32 {
        (self.0 >> 22) & 0x3
    }

    pub fn condition_reference(self) -> [bool; 2] {
        [(self.0 >> 25) & 1 != 0, (self.0 >> 24) & 1 != 0]
    }

    pub fn compare_modes(self) -> [u32; 2] {
        [(self.0 >> 24) & 0x7, (self.0 >> 21) & 0x7]
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OperandDescriptor(pub u32);

impl OperandDescriptor {
    pub fn destination_mask(self) -> u32 {
        self.0 & 0xF
    }

    pub fn source(self, source: u32) -> ([u8; 4], bool) {
        let shift = [5, 14, 23][(source as usize - 1).min(2)];
        let pattern = (self.0 >> shift) & 0xFF;
        let pick = |component: u32| ((pattern >> (6 - component * 2)) & 3) as u8;
        ([pick(0), pick(1), pick(2), pick(3)], (self.0 >> (shift - 1)) & 1 != 0)
    }

    pub fn apply_source1(self, value: [f32; 4]) -> [f32; 4] {
        swizzle(value, (self.0 >> 5) & 0xFF, (self.0 >> 4) & 1 != 0)
    }

    pub fn apply_source2(self, value: [f32; 4]) -> [f32; 4] {
        swizzle(value, (self.0 >> 14) & 0xFF, (self.0 >> 13) & 1 != 0)
    }

    pub fn apply_source3(self, value: [f32; 4]) -> [f32; 4] {
        swizzle(value, (self.0 >> 23) & 0xFF, (self.0 >> 22) & 1 != 0)
    }
}

fn swizzle(value: [f32; 4], pattern: u32, negate: bool) -> [f32; 4] {
    let pick = |component: u32| value[((pattern >> (6 - component * 2)) & 3) as usize];
    let mut out = [pick(0), pick(1), pick(2), pick(3)];
    if negate {
        for component in &mut out {
            *component = -*component;
        }
    }
    out
}

pub fn decode_float24(raw: u32) -> f32 {
    let raw = raw & 0x00FF_FFFF;
    if raw == 0 {
        return 0.0;
    }
    let sign = (raw >> 23) & 1;
    let exponent = (raw >> 16) & 0x7F;
    let mantissa = raw & 0xFFFF;

    if exponent == 0 {
        return if sign != 0 { -0.0 } else { 0.0 };
    }
    if exponent == 0x7F {
        return if sign != 0 {
            f32::NEG_INFINITY
        } else {
            f32::INFINITY
        };
    }

    let bits = (sign << 31) | ((exponent + 64) << 23) | (mantissa << 7);
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float24_decodes_simple_values() {
        assert_eq!(decode_float24(63 << 16), 1.0);
        assert_eq!(decode_float24(64 << 16), 2.0);
        assert_eq!(decode_float24(62 << 16), 0.5);
        assert_eq!(decode_float24((1 << 23) | (63 << 16)), -1.0);
        assert_eq!(decode_float24(0), 0.0);
    }

    #[test]
    fn swizzle_takes_x_from_the_top_pair() {
        let value = [1.0, 2.0, 3.0, 4.0];
        assert_eq!(swizzle(value, 0b00_01_10_11, false), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(swizzle(value, 0b00_00_00_00, false), [1.0; 4]);
        assert_eq!(swizzle(value, 0b11_10_01_00, false), [4.0, 3.0, 2.0, 1.0]);
        assert_eq!(swizzle(value, 0b00_00_00_00, true), [-1.0; 4]);
    }

    #[test]
    fn decodes_an_instruction_the_way_hardware_does() {
        let instruction = Instruction(0x13 << 26);
        assert_eq!(instruction.opcode(), OpCode::Mov);
        assert_eq!(instruction.destination(), 0);
        assert_eq!(instruction.sources().0, 0);
    }
}
