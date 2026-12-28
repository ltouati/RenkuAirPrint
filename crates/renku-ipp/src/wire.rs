// Copyright 2026, RenkuOS Contributors.
// SPDX-License-Identifier: MIT

#![forbid(unsafe_code)]

pub const IPP_VERSION_2_0: u16 = 0x0200;
pub const MAX_IPP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_COLLECTION_DEPTH: usize = 8;
pub const MAX_ATTRIBUTES: usize = 8192;
pub const MAX_GROUPS: usize = 64;

// Delimiter tags (RFC 8010 §3.5.1)
pub const TAG_OPERATION_ATTRIBUTES: u8 = 0x01;
pub const TAG_JOB_ATTRIBUTES: u8 = 0x02;
pub const TAG_END_OF_ATTRIBUTES: u8 = 0x03;
pub const TAG_PRINTER_ATTRIBUTES: u8 = 0x04;
pub const TAG_UNSUPPORTED_ATTRIBUTES: u8 = 0x05;

// Out-of-band tags
pub const TAG_UNSUPPORTED: u8 = 0x10;
pub const TAG_UNKNOWN: u8 = 0x12;
pub const TAG_NO_VALUE: u8 = 0x13;

// Value tags (RFC 8010 §3.5.2)
pub const TAG_INTEGER: u8 = 0x21;
pub const TAG_BOOLEAN: u8 = 0x22;
pub const TAG_ENUM: u8 = 0x23;
pub const TAG_OCTET_STRING: u8 = 0x30;
pub const TAG_DATETIME: u8 = 0x31;
pub const TAG_RESOLUTION: u8 = 0x32;
pub const TAG_RANGE_OF_INTEGER: u8 = 0x33;
pub const TAG_BEG_COLLECTION: u8 = 0x34;
pub const TAG_TEXT_WITH_LANGUAGE: u8 = 0x35;
pub const TAG_NAME_WITH_LANGUAGE: u8 = 0x36;
pub const TAG_END_COLLECTION: u8 = 0x37;
pub const TAG_TEXT_WITHOUT_LANGUAGE: u8 = 0x41;
pub const TAG_NAME_WITHOUT_LANGUAGE: u8 = 0x42;
pub const TAG_KEYWORD: u8 = 0x44;
pub const TAG_URI: u8 = 0x45;
pub const TAG_URI_SCHEME: u8 = 0x46;
pub const TAG_CHARSET: u8 = 0x47;
pub const TAG_NATURAL_LANGUAGE: u8 = 0x48;
pub const TAG_MIME_MEDIA_TYPE: u8 = 0x49;
pub const TAG_MEMBER_ATTR_NAME: u8 = 0x4A;

// Operation IDs (RFC 8011)
pub const OP_PRINT_JOB: u16 = 0x0002;
pub const OP_VALIDATE_JOB: u16 = 0x0004;
pub const OP_CREATE_JOB: u16 = 0x0005;
pub const OP_SEND_DOCUMENT: u16 = 0x0006;
pub const OP_CANCEL_JOB: u16 = 0x0008;
pub const OP_GET_JOB_ATTRIBUTES: u16 = 0x0009;
pub const OP_GET_JOBS: u16 = 0x000A;
pub const OP_GET_PRINTER_ATTRIBUTES: u16 = 0x000B;

// Status codes
pub const STATUS_OK: u16 = 0x0000;
pub const STATUS_OK_IGNORED_OR_SUBSTITUTED: u16 = 0x0001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IppValue {
    Integer(i32),
    Boolean(bool),
    Enum(i32),
    OctetString(Vec<u8>),
    DateTime([u8; 11]),
    Resolution { x: i32, y: i32, units: u8 },
    RangeOfInteger { lower: i32, upper: i32 },
    TextWithLanguage { lang: String, text: String },
    NameWithLanguage { lang: String, name: String },
    Text(String),
    Name(String),
    Keyword(String),
    Uri(String),
    UriScheme(String),
    Charset(String),
    NaturalLanguage(String),
    MimeMediaType(String),
    Collection(Vec<IppAttribute>),
    Unsupported,
    Unknown,
    NoValue,
}

impl IppValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            IppValue::Text(s)
            | IppValue::Name(s)
            | IppValue::Keyword(s)
            | IppValue::Uri(s)
            | IppValue::UriScheme(s)
            | IppValue::Charset(s)
            | IppValue::NaturalLanguage(s)
            | IppValue::MimeMediaType(s) => Some(s.as_str()),
            IppValue::TextWithLanguage { text, .. } => Some(text.as_str()),
            IppValue::NameWithLanguage { name, .. } => Some(name.as_str()),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            IppValue::Integer(v) | IppValue::Enum(v) => Some(*v),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IppAttribute {
    pub name: String,
    pub values: Vec<IppValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeGroup {
    pub tag: u8,
    pub attributes: Vec<IppAttribute>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IppMessage {
    pub version: u16,
    pub code: u16,
    pub request_id: u32,
    pub groups: Vec<AttributeGroup>,
}

fn push_len_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() > usize::from(u16::MAX) {
        return Err("IPP field exceeds u16::MAX bytes".into());
    }
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn encode_value_entry(
    out: &mut Vec<u8>,
    name: &str,
    value: &IppValue,
    depth: usize,
) -> Result<(), String> {
    if depth > MAX_COLLECTION_DEPTH {
        return Err("IPP collection nesting exceeds MAX_COLLECTION_DEPTH".into());
    }
    match value {
        IppValue::Integer(v) => {
            out.push(TAG_INTEGER);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&4u16.to_be_bytes());
            out.extend_from_slice(&v.to_be_bytes());
        }
        IppValue::Boolean(b) => {
            out.push(TAG_BOOLEAN);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&1u16.to_be_bytes());
            out.push(u8::from(*b));
        }
        IppValue::Enum(v) => {
            out.push(TAG_ENUM);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&4u16.to_be_bytes());
            out.extend_from_slice(&v.to_be_bytes());
        }
        IppValue::OctetString(b) => {
            out.push(TAG_OCTET_STRING);
            push_len_bytes(out, name.as_bytes())?;
            push_len_bytes(out, b)?;
        }
        IppValue::DateTime(dt) => {
            out.push(TAG_DATETIME);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&11u16.to_be_bytes());
            out.extend_from_slice(dt);
        }
        IppValue::Resolution { x, y, units } => {
            out.push(TAG_RESOLUTION);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&9u16.to_be_bytes());
            out.extend_from_slice(&x.to_be_bytes());
            out.extend_from_slice(&y.to_be_bytes());
            out.push(*units);
        }
        IppValue::RangeOfInteger { lower, upper } => {
            out.push(TAG_RANGE_OF_INTEGER);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&8u16.to_be_bytes());
            out.extend_from_slice(&lower.to_be_bytes());
            out.extend_from_slice(&upper.to_be_bytes());
        }
        IppValue::TextWithLanguage { lang, text } => {
            out.push(TAG_TEXT_WITH_LANGUAGE);
            push_len_bytes(out, name.as_bytes())?;
            let mut inner = Vec::with_capacity(4 + lang.len() + text.len());
            push_len_bytes(&mut inner, lang.as_bytes())?;
            push_len_bytes(&mut inner, text.as_bytes())?;
            push_len_bytes(out, &inner)?;
        }
        IppValue::NameWithLanguage { lang, name: val } => {
            out.push(TAG_NAME_WITH_LANGUAGE);
            push_len_bytes(out, name.as_bytes())?;
            let mut inner = Vec::with_capacity(4 + lang.len() + val.len());
            push_len_bytes(&mut inner, lang.as_bytes())?;
            push_len_bytes(&mut inner, val.as_bytes())?;
            push_len_bytes(out, &inner)?;
        }
        IppValue::Text(s) => encode_str_val(out, TAG_TEXT_WITHOUT_LANGUAGE, name, s)?,
        IppValue::Name(s) => encode_str_val(out, TAG_NAME_WITHOUT_LANGUAGE, name, s)?,
        IppValue::Keyword(s) => encode_str_val(out, TAG_KEYWORD, name, s)?,
        IppValue::Uri(s) => encode_str_val(out, TAG_URI, name, s)?,
        IppValue::UriScheme(s) => encode_str_val(out, TAG_URI_SCHEME, name, s)?,
        IppValue::Charset(s) => encode_str_val(out, TAG_CHARSET, name, s)?,
        IppValue::NaturalLanguage(s) => encode_str_val(out, TAG_NATURAL_LANGUAGE, name, s)?,
        IppValue::MimeMediaType(s) => encode_str_val(out, TAG_MIME_MEDIA_TYPE, name, s)?,
        IppValue::Unsupported => encode_oob(out, TAG_UNSUPPORTED, name)?,
        IppValue::Unknown => encode_oob(out, TAG_UNKNOWN, name)?,
        IppValue::NoValue => encode_oob(out, TAG_NO_VALUE, name)?,
        IppValue::Collection(members) => {
            out.push(TAG_BEG_COLLECTION);
            push_len_bytes(out, name.as_bytes())?;
            out.extend_from_slice(&0u16.to_be_bytes());
            for member in members {
                out.push(TAG_MEMBER_ATTR_NAME);
                out.extend_from_slice(&0u16.to_be_bytes());
                push_len_bytes(out, member.name.as_bytes())?;
                for val in &member.values {
                    encode_value_entry(out, "", val, depth + 1)?;
                }
            }
            out.push(TAG_END_COLLECTION);
            out.extend_from_slice(&0u16.to_be_bytes());
            out.extend_from_slice(&0u16.to_be_bytes());
        }
    }
    Ok(())
}

fn encode_str_val(out: &mut Vec<u8>, tag: u8, name: &str, val: &str) -> Result<(), String> {
    out.push(tag);
    push_len_bytes(out, name.as_bytes())?;
    push_len_bytes(out, val.as_bytes())
}

fn encode_oob(out: &mut Vec<u8>, tag: u8, name: &str) -> Result<(), String> {
    out.push(tag);
    push_len_bytes(out, name.as_bytes())?;
    out.extend_from_slice(&0u16.to_be_bytes());
    Ok(())
}

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    attr_count: usize,
}

impl<'a> Decoder<'a> {
    fn read_u8(&mut self) -> Result<u8, String> {
        if self.pos >= self.data.len() {
            return Err("unexpected EOF reading u8".into());
        }
        let b = self.data[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let slice = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([slice[0], slice[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let slice = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "IPP offset overflow".to_string())?;
        if end > self.data.len() {
            return Err("unexpected EOF reading IPP bytes".into());
        }
        let out = &self.data[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn read_len_string(&mut self) -> Result<String, String> {
        let len = usize::from(self.read_u16()?);
        let bytes = self.read_bytes(len)?;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn decode_value(&mut self, tag: u8, depth: usize) -> Result<IppValue, String> {
        let vlen = usize::from(self.read_u16()?);
        if tag == TAG_BEG_COLLECTION {
            if vlen != 0 {
                let _ = self.read_bytes(vlen)?;
            }
            if depth >= MAX_COLLECTION_DEPTH {
                return Err("IPP collection nesting exceeds MAX_COLLECTION_DEPTH".into());
            }
            return self.decode_collection(depth + 1);
        }
        let vbytes = self.read_bytes(vlen)?;
        match tag {
            TAG_UNSUPPORTED => Ok(IppValue::Unsupported),
            TAG_UNKNOWN => Ok(IppValue::Unknown),
            TAG_NO_VALUE => Ok(IppValue::NoValue),
            TAG_INTEGER => {
                if vlen != 4 {
                    return Err("invalid IPP integer length".into());
                }
                Ok(IppValue::Integer(i32::from_be_bytes([
                    vbytes[0], vbytes[1], vbytes[2], vbytes[3],
                ])))
            }
            TAG_BOOLEAN => {
                if vlen != 1 {
                    return Err("invalid IPP boolean length".into());
                }
                Ok(IppValue::Boolean(vbytes[0] != 0))
            }
            TAG_ENUM => {
                if vlen != 4 {
                    return Err("invalid IPP enum length".into());
                }
                Ok(IppValue::Enum(i32::from_be_bytes([
                    vbytes[0], vbytes[1], vbytes[2], vbytes[3],
                ])))
            }
            TAG_OCTET_STRING => Ok(IppValue::OctetString(vbytes.to_vec())),
            TAG_DATETIME => {
                if vlen != 11 {
                    return Err("invalid IPP dateTime length".into());
                }
                let mut dt = [0u8; 11];
                dt.copy_from_slice(vbytes);
                Ok(IppValue::DateTime(dt))
            }
            TAG_RESOLUTION => {
                if vlen != 9 {
                    return Err("invalid IPP resolution length".into());
                }
                let x = i32::from_be_bytes([vbytes[0], vbytes[1], vbytes[2], vbytes[3]]);
                let y = i32::from_be_bytes([vbytes[4], vbytes[5], vbytes[6], vbytes[7]]);
                Ok(IppValue::Resolution {
                    x,
                    y,
                    units: vbytes[8],
                })
            }
            TAG_RANGE_OF_INTEGER => {
                if vlen != 8 {
                    return Err("invalid IPP rangeOfInteger length".into());
                }
                let lower = i32::from_be_bytes([vbytes[0], vbytes[1], vbytes[2], vbytes[3]]);
                let upper = i32::from_be_bytes([vbytes[4], vbytes[5], vbytes[6], vbytes[7]]);
                Ok(IppValue::RangeOfInteger { lower, upper })
            }
            TAG_TEXT_WITH_LANGUAGE | TAG_NAME_WITH_LANGUAGE => {
                let mut sub = Decoder {
                    data: vbytes,
                    pos: 0,
                    attr_count: 0,
                };
                let lang = sub.read_len_string()?;
                let text = sub.read_len_string()?;
                if tag == TAG_TEXT_WITH_LANGUAGE {
                    Ok(IppValue::TextWithLanguage { lang, text })
                } else {
                    Ok(IppValue::NameWithLanguage { lang, name: text })
                }
            }
            TAG_TEXT_WITHOUT_LANGUAGE => {
                Ok(IppValue::Text(String::from_utf8_lossy(vbytes).into_owned()))
            }
            TAG_NAME_WITHOUT_LANGUAGE => {
                Ok(IppValue::Name(String::from_utf8_lossy(vbytes).into_owned()))
            }
            TAG_KEYWORD => Ok(IppValue::Keyword(
                String::from_utf8_lossy(vbytes).into_owned(),
            )),
            TAG_URI => Ok(IppValue::Uri(String::from_utf8_lossy(vbytes).into_owned())),
            TAG_URI_SCHEME => Ok(IppValue::UriScheme(
                String::from_utf8_lossy(vbytes).into_owned(),
            )),
            TAG_CHARSET => Ok(IppValue::Charset(
                String::from_utf8_lossy(vbytes).into_owned(),
            )),
            TAG_NATURAL_LANGUAGE => Ok(IppValue::NaturalLanguage(
                String::from_utf8_lossy(vbytes).into_owned(),
            )),
            TAG_MIME_MEDIA_TYPE => Ok(IppValue::MimeMediaType(
                String::from_utf8_lossy(vbytes).into_owned(),
            )),
            _ => Ok(IppValue::OctetString(vbytes.to_vec())),
        }
    }

    fn decode_collection(&mut self, depth: usize) -> Result<IppValue, String> {
        let mut members: Vec<IppAttribute> = Vec::new();
        loop {
            let tag = self.read_u8()?;
            if tag <= 0x0F {
                return Err("unexpected IPP delimiter tag inside collection".into());
            }
            if tag == TAG_END_COLLECTION {
                let nlen = usize::from(self.read_u16()?);
                let _ = self.read_bytes(nlen)?;
                let vlen = usize::from(self.read_u16()?);
                let _ = self.read_bytes(vlen)?;
                return Ok(IppValue::Collection(members));
            }
            self.attr_count += 1;
            if self.attr_count > MAX_ATTRIBUTES {
                return Err("IPP attribute count exceeds MAX_ATTRIBUTES".into());
            }
            let _name = self.read_len_string()?;
            if tag == TAG_MEMBER_ATTR_NAME {
                let member_name = self.read_len_string()?;
                members.push(IppAttribute {
                    name: member_name,
                    values: Vec::new(),
                });
            } else {
                let val = self.decode_value(tag, depth)?;
                let last = members
                    .last_mut()
                    .ok_or_else(|| "collection value before memberAttrName".to_string())?;
                last.values.push(val);
            }
        }
    }
}

impl IppMessage {
    pub fn new(version: u16, code: u16, request_id: u32) -> Self {
        Self {
            version,
            code,
            request_id,
            groups: Vec::new(),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.code <= 0x00FF
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.code.to_be_bytes());
        out.extend_from_slice(&self.request_id.to_be_bytes());
        for group in &self.groups {
            out.push(group.tag);
            for attr in &group.attributes {
                for (idx, val) in attr.values.iter().enumerate() {
                    let name = if idx == 0 { attr.name.as_str() } else { "" };
                    encode_value_entry(&mut out, name, val, 0)?;
                }
            }
        }
        out.push(TAG_END_OF_ATTRIBUTES);
        if out.len() > MAX_IPP_MESSAGE_BYTES {
            return Err("encoded IPP message exceeds MAX_IPP_MESSAGE_BYTES".into());
        }
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<(Self, usize), String> {
        if data.len() < 9 || data.len() > MAX_IPP_MESSAGE_BYTES {
            return Err("invalid IPP message size".into());
        }
        let mut dec = Decoder {
            data,
            pos: 0,
            attr_count: 0,
        };
        let version = dec.read_u16()?;
        let code = dec.read_u16()?;
        let request_id = dec.read_u32()?;
        let mut groups: Vec<AttributeGroup> = Vec::new();
        let mut saw_end = false;

        while dec.pos < data.len() {
            let tag = dec.read_u8()?;
            if tag == TAG_END_OF_ATTRIBUTES {
                saw_end = true;
                break;
            }
            if tag <= 0x0F {
                if groups.len() >= MAX_GROUPS {
                    return Err("IPP attribute group count exceeds MAX_GROUPS".into());
                }
                groups.push(AttributeGroup {
                    tag,
                    attributes: Vec::new(),
                });
                continue;
            }
            if tag == TAG_END_COLLECTION || tag == TAG_MEMBER_ATTR_NAME {
                return Err("unexpected collection tag outside begCollection".into());
            }
            dec.attr_count += 1;
            if dec.attr_count > MAX_ATTRIBUTES {
                return Err("IPP attribute count exceeds MAX_ATTRIBUTES".into());
            }
            let name = dec.read_len_string()?;
            let val = dec.decode_value(tag, 0)?;
            let group = groups
                .last_mut()
                .ok_or_else(|| "IPP attribute before delimiter tag".to_string())?;
            if name.is_empty() {
                let prev = group
                    .attributes
                    .last_mut()
                    .ok_or_else(|| "IPP 1setOf continuation without preceding attribute".to_string())?;
                prev.values.push(val);
            } else {
                group.attributes.push(IppAttribute {
                    name,
                    values: vec![val],
                });
            }
        }

        if !saw_end {
            return Err("missing IPP end-of-attributes tag".into());
        }
        Ok((
            Self {
                version,
                code,
                request_id,
                groups,
            },
            dec.pos,
        ))
    }

    pub fn find_attr(&self, group_tag: u8, name: &str) -> Option<&IppAttribute> {
        self.groups
            .iter()
            .filter(|g| g.tag == group_tag)
            .flat_map(|g| g.attributes.iter())
            .find(|a| a.name == name)
    }
}
