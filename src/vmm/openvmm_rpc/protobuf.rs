//! Minimal pure-Rust protobuf wire encoder and decoder.

/// Minimal pure-Rust protobuf wire encoder.
#[derive(Debug, Default)]
pub struct PbEncoder {
    buf: Vec<u8>,
}

impl PbEncoder {
    /// Creates an empty protobuf encoder.
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Consumes the encoder and returns the encoded wire bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Appends a base-128 varint.
    pub fn write_varint(&mut self, mut val: u64) {
        loop {
            let mut byte = (val & 0x7F) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            self.buf.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    fn write_tag(&mut self, field_num: u32, wire_type: u32) {
        self.write_varint(u64::from((field_num << 3) | (wire_type & 0x7)));
    }

    /// Encodes a proto3 `uint32` field (omitted if 0).
    pub fn write_uint32(&mut self, field_num: u32, val: u32) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(u64::from(val));
        }
    }

    /// Encodes a proto3 `optional uint32` field (always written when `Some`).
    pub fn write_optional_uint32(&mut self, field_num: u32, val: Option<u32>) {
        if let Some(v) = val {
            self.write_tag(field_num, 0);
            self.write_varint(u64::from(v));
        }
    }

    /// Encodes a proto3 `uint64` field (omitted if 0).
    pub fn write_uint64(&mut self, field_num: u32, val: u64) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(val);
        }
    }

    /// Encodes a proto3 `bool` field (omitted if false).
    pub fn write_bool(&mut self, field_num: u32, val: bool) {
        if val {
            self.write_tag(field_num, 0);
            self.write_varint(1);
        }
    }

    /// Encodes a proto3 enum field (omitted if 0).
    pub fn write_enum(&mut self, field_num: u32, val: i32) {
        if val != 0 {
            self.write_tag(field_num, 0);
            self.write_varint(val as u64);
        }
    }

    /// Encodes a proto3 `string` field (omitted if empty).
    pub fn write_string(&mut self, field_num: u32, val: &str) {
        if !val.is_empty() {
            self.write_bytes_always(field_num, val.as_bytes());
        }
    }

    /// Encodes a proto3 `bytes` field (omitted if empty).
    pub fn write_bytes(&mut self, field_num: u32, val: &[u8]) {
        if !val.is_empty() {
            self.write_bytes_always(field_num, val);
        }
    }

    /// Encodes a length-delimited field unconditionally (used for sub-messages).
    pub fn write_bytes_always(&mut self, field_num: u32, val: &[u8]) {
        self.write_tag(field_num, 2);
        self.write_varint(val.len() as u64);
        self.buf.extend_from_slice(val);
    }
}

/// Decoded wire value from [`PbDecoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PbValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

/// Minimal pure-Rust protobuf wire decoder.
pub struct PbDecoder<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PbDecoder<'a> {
    /// Creates a decoder over a serialized protobuf byte slice.
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut result = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| "Truncated protobuf varint".to_owned())?;
            self.pos += 1;
            result |= u64::from(byte & 0x7F)
                .checked_shl(shift)
                .ok_or_else(|| "Protobuf varint overflow".to_owned())?;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err("Protobuf varint exceeded 10 bytes".to_owned())
    }

    /// Decodes the next `(field_number, value)` pair, or `None` at end of buffer.
    pub fn next_field(&mut self) -> Result<Option<(u32, PbValue<'a>)>, String> {
        if self.pos >= self.data.len() {
            return Ok(None);
        }
        let tag = self.read_varint()?;
        let field_num = u32::try_from(tag >> 3)
            .map_err(|_| format!("Protobuf field number out of range: {tag}"))?;
        let wire_type = (tag & 0x7) as u32;
        match wire_type {
            0 => Ok(Some((field_num, PbValue::Varint(self.read_varint()?)))),
            1 => {
                let slice = self
                    .data
                    .get(self.pos..self.pos + 8)
                    .ok_or_else(|| "Truncated protobuf fixed64".to_owned())?;
                self.pos += 8;
                let mut arr = [0u8; 8];
                arr.copy_from_slice(slice);
                Ok(Some((field_num, PbValue::Fixed64(u64::from_le_bytes(arr)))))
            }
            2 => {
                let len = usize::try_from(self.read_varint()?)
                    .map_err(|_| "Protobuf length-delimited size overflow".to_owned())?;
                let end = self
                    .pos
                    .checked_add(len)
                    .ok_or_else(|| "Protobuf length-delimited end overflow".to_owned())?;
                let slice = self
                    .data
                    .get(self.pos..end)
                    .ok_or_else(|| "Truncated protobuf length-delimited field".to_owned())?;
                self.pos = end;
                Ok(Some((field_num, PbValue::Bytes(slice))))
            }
            5 => {
                let slice = self
                    .data
                    .get(self.pos..self.pos + 4)
                    .ok_or_else(|| "Truncated protobuf fixed32".to_owned())?;
                self.pos += 4;
                let mut arr = [0u8; 4];
                arr.copy_from_slice(slice);
                Ok(Some((field_num, PbValue::Fixed32(u32::from_le_bytes(arr)))))
            }
            other => Err(format!("Unsupported protobuf wire type {other}")),
        }
    }
}
