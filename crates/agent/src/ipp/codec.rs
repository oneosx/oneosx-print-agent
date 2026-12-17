//! IPP/2.0 message encoding and decoding (RFC 8010 section 3).
//!
//! A message is a version, an operation id (requests) or status code
//! (responses), a request id and attribute groups; document data follows the
//! end-of-attributes tag and is handled by the transport.

use std::fmt;

/// Delimiter tags that start an attribute group.
pub(crate) mod group {
    pub const OPERATION: u8 = 0x01;
    pub const JOB: u8 = 0x02;
    pub const END: u8 = 0x03;
    pub const PRINTER: u8 = 0x04;
}

/// Value tags (RFC 8010 section 3.5.2).
pub(crate) mod tag {
    pub const INTEGER: u8 = 0x21;
    pub const BOOLEAN: u8 = 0x22;
    pub const ENUM: u8 = 0x23;
    pub const OCTET_STRING: u8 = 0x30;
    pub const DATE_TIME: u8 = 0x31;
    pub const RESOLUTION: u8 = 0x32;
    pub const RANGE_OF_INTEGER: u8 = 0x33;
    pub const BEGIN_COLLECTION: u8 = 0x34;
    pub const TEXT_WITH_LANGUAGE: u8 = 0x35;
    pub const NAME_WITH_LANGUAGE: u8 = 0x36;
    pub const END_COLLECTION: u8 = 0x37;
    pub const TEXT: u8 = 0x41;
    pub const NAME: u8 = 0x42;
    pub const KEYWORD: u8 = 0x44;
    pub const URI: u8 = 0x45;
    pub const URI_SCHEME: u8 = 0x46;
    pub const CHARSET: u8 = 0x47;
    pub const NATURAL_LANGUAGE: u8 = 0x48;
    pub const MIME_MEDIA_TYPE: u8 = 0x49;
    pub const MEMBER_ATTR_NAME: u8 = 0x4A;
}

/// Collections deeper than this are refused (media-col nests three levels).
const MAX_DEPTH: usize = 16;

/// `units` of a resolution value.
pub(crate) const DOTS_PER_INCH: i8 = 3;
pub(crate) const DOTS_PER_CM: i8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    Integer(i32),
    Boolean(bool),
    Enum(i32),
    OctetString(Vec<u8>),
    DateTime([u8; 11]),
    Resolution {
        x: i32,
        y: i32,
        units: i8,
    },
    Range {
        lower: i32,
        upper: i32,
    },
    TextWithLanguage {
        language: String,
        text: String,
    },
    NameWithLanguage {
        language: String,
        name: String,
    },
    Text(String),
    Name(String),
    Keyword(String),
    Uri(String),
    UriScheme(String),
    Charset(String),
    NaturalLanguage(String),
    MimeType(String),
    Collection(Vec<Attribute>),
    /// `unsupported`, `unknown`, `no-value` and other out-of-band values.
    OutOfBand(u8),
    /// A value type this client does not interpret, kept verbatim.
    Other {
        tag: u8,
        data: Vec<u8>,
    },
}

impl Value {
    /// Keyword, text, name, URI, MIME type and similar string values.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s)
            | Value::Name(s)
            | Value::Keyword(s)
            | Value::Uri(s)
            | Value::UriScheme(s)
            | Value::Charset(s)
            | Value::NaturalLanguage(s)
            | Value::MimeType(s)
            | Value::TextWithLanguage { text: s, .. }
            | Value::NameWithLanguage { name: s, .. } => Some(s),
            _ => None,
        }
    }

    /// Integer and enum values.
    pub(crate) fn as_int(&self) -> Option<i32> {
        match self {
            Value::Integer(n) | Value::Enum(n) => Some(*n),
            _ => None,
        }
    }

    fn tag(&self) -> u8 {
        match self {
            Value::Integer(_) => tag::INTEGER,
            Value::Boolean(_) => tag::BOOLEAN,
            Value::Enum(_) => tag::ENUM,
            Value::OctetString(_) => tag::OCTET_STRING,
            Value::DateTime(_) => tag::DATE_TIME,
            Value::Resolution { .. } => tag::RESOLUTION,
            Value::Range { .. } => tag::RANGE_OF_INTEGER,
            Value::TextWithLanguage { .. } => tag::TEXT_WITH_LANGUAGE,
            Value::NameWithLanguage { .. } => tag::NAME_WITH_LANGUAGE,
            Value::Text(_) => tag::TEXT,
            Value::Name(_) => tag::NAME,
            Value::Keyword(_) => tag::KEYWORD,
            Value::Uri(_) => tag::URI,
            Value::UriScheme(_) => tag::URI_SCHEME,
            Value::Charset(_) => tag::CHARSET,
            Value::NaturalLanguage(_) => tag::NATURAL_LANGUAGE,
            Value::MimeType(_) => tag::MIME_MEDIA_TYPE,
            Value::Collection(_) => tag::BEGIN_COLLECTION,
            Value::OutOfBand(tag) | Value::Other { tag, .. } => *tag,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attribute {
    pub name: String,
    /// At least one value.
    pub values: Vec<Value>,
}

impl Attribute {
    pub(crate) fn new(name: &str, value: Value) -> Self {
        Self {
            name: name.to_owned(),
            values: vec![value],
        }
    }

    pub(crate) fn with_values(name: &str, values: Vec<Value>) -> Self {
        Self {
            name: name.to_owned(),
            values,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    pub tag: u8,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub version: (u8, u8),
    /// Operation id in requests, status code in responses.
    pub code: u16,
    pub request_id: u32,
    pub groups: Vec<Group>,
}

impl Message {
    /// First attribute called `name` in a group with tag `group`.
    pub(crate) fn attribute(&self, group: u8, name: &str) -> Option<&Attribute> {
        self.groups
            .iter()
            .filter(|g| g.tag == group)
            .flat_map(|g| g.attributes.iter())
            .find(|a| a.name == name)
    }

    /// Encodes the message including the end-of-attributes tag.
    pub(crate) fn encode(&self) -> Result<Vec<u8>, EncodeError> {
        let mut out = Vec::with_capacity(512);
        out.extend_from_slice(&[self.version.0, self.version.1]);
        out.extend_from_slice(&self.code.to_be_bytes());
        out.extend_from_slice(&self.request_id.to_be_bytes());
        for group in &self.groups {
            out.push(group.tag);
            for attribute in &group.attributes {
                encode_attribute(&mut out, attribute, 0)?;
            }
        }
        out.push(group::END);
        Ok(out)
    }

    /// Decodes a message; returns it and the offset of the document data
    /// that follows the attributes.
    pub(crate) fn decode(input: &[u8]) -> Result<(Message, usize), DecodeError> {
        let mut reader = Reader { input, pos: 0 };
        let version = (reader.u8()?, reader.u8()?);
        let code = reader.u16()?;
        let request_id = reader.u32()?;
        let mut groups: Vec<Group> = Vec::new();
        loop {
            let tag = reader.u8()?;
            if tag == group::END {
                break;
            }
            if tag < 0x10 {
                groups.push(Group {
                    tag,
                    attributes: Vec::new(),
                });
                continue;
            }
            let group = groups
                .last_mut()
                .ok_or(DecodeError("attribute before the first group"))?;
            let name_len = usize::from(reader.u16()?);
            let name = reader.string(name_len)?;
            let value = decode_value(&mut reader, tag, 0)?;
            if name.is_empty() {
                let attribute = group
                    .attributes
                    .last_mut()
                    .ok_or(DecodeError("additional value without an attribute"))?;
                attribute.values.push(value);
            } else {
                group.attributes.push(Attribute {
                    name,
                    values: vec![value],
                });
            }
        }
        Ok((
            Message {
                version,
                code,
                request_id,
                groups,
            },
            reader.pos,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EncodeError(pub &'static str);

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecodeError(pub &'static str);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

fn encode_attribute(
    out: &mut Vec<u8>,
    attribute: &Attribute,
    depth: usize,
) -> Result<(), EncodeError> {
    if attribute.name.is_empty() {
        return Err(EncodeError("attribute name is empty"));
    }
    for (index, value) in attribute.values.iter().enumerate() {
        let name = if index == 0 {
            attribute.name.as_str()
        } else {
            ""
        };
        encode_value(out, name, value, depth)?;
    }
    Ok(())
}

fn encode_value(
    out: &mut Vec<u8>,
    name: &str,
    value: &Value,
    depth: usize,
) -> Result<(), EncodeError> {
    out.push(value.tag());
    push_bytes(out, name.as_bytes())?;
    match value {
        Value::Integer(n) | Value::Enum(n) => push_bytes(out, &n.to_be_bytes()),
        Value::Boolean(b) => push_bytes(out, &[u8::from(*b)]),
        Value::OctetString(data) | Value::Other { data, .. } => push_bytes(out, data),
        Value::DateTime(data) => push_bytes(out, data),
        Value::Resolution { x, y, units } => {
            let mut data = [0u8; 9];
            data[..4].copy_from_slice(&x.to_be_bytes());
            data[4..8].copy_from_slice(&y.to_be_bytes());
            data[8] = units.to_be_bytes()[0];
            push_bytes(out, &data)
        }
        Value::Range { lower, upper } => {
            let mut data = [0u8; 8];
            data[..4].copy_from_slice(&lower.to_be_bytes());
            data[4..].copy_from_slice(&upper.to_be_bytes());
            push_bytes(out, &data)
        }
        Value::TextWithLanguage { language, text: s }
        | Value::NameWithLanguage { language, name: s } => {
            let mut data = Vec::with_capacity(4 + language.len() + s.len());
            push_bytes(&mut data, language.as_bytes())?;
            push_bytes(&mut data, s.as_bytes())?;
            push_bytes(out, &data)
        }
        Value::Text(s)
        | Value::Name(s)
        | Value::Keyword(s)
        | Value::Uri(s)
        | Value::UriScheme(s)
        | Value::Charset(s)
        | Value::NaturalLanguage(s)
        | Value::MimeType(s) => push_bytes(out, s.as_bytes()),
        Value::OutOfBand(_) => push_bytes(out, &[]),
        Value::Collection(members) => {
            if depth >= MAX_DEPTH {
                return Err(EncodeError("collections are nested too deeply"));
            }
            push_bytes(out, &[])?;
            for member in members {
                out.push(tag::MEMBER_ATTR_NAME);
                push_bytes(out, &[])?;
                push_bytes(out, member.name.as_bytes())?;
                for value in &member.values {
                    encode_value(out, "", value, depth + 1)?;
                }
            }
            out.push(tag::END_COLLECTION);
            push_bytes(out, &[])?;
            push_bytes(out, &[])
        }
    }
}

/// Writes a 2-byte length followed by `data`.
fn push_bytes(out: &mut Vec<u8>, data: &[u8]) -> Result<(), EncodeError> {
    let len =
        u16::try_from(data.len()).map_err(|_| EncodeError("value longer than 65535 bytes"))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(data);
    Ok(())
}

struct Reader<'a> {
    input: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.input.len())
            .ok_or(DecodeError("message is truncated"))?;
        let bytes = &self.input[self.pos..end];
        self.pos = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn string(&mut self, len: usize) -> Result<String, DecodeError> {
        Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
    }
}

fn be_i32(bytes: &[u8]) -> i32 {
    i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Decodes one value whose tag and name were already read. Collections
/// consume everything up to and including their end tag.
fn decode_value(
    reader: &mut Reader<'_>,
    value_tag: u8,
    depth: usize,
) -> Result<Value, DecodeError> {
    let len = usize::from(reader.u16()?);
    let data = reader.take(len)?;
    let fixed = |expected: usize| {
        if len == expected {
            Ok(())
        } else {
            Err(DecodeError("value has the wrong length for its type"))
        }
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok(match value_tag {
        tag::INTEGER => {
            fixed(4)?;
            Value::Integer(be_i32(data))
        }
        tag::ENUM => {
            fixed(4)?;
            Value::Enum(be_i32(data))
        }
        tag::BOOLEAN => {
            fixed(1)?;
            Value::Boolean(data[0] != 0)
        }
        tag::OCTET_STRING => Value::OctetString(data.to_vec()),
        tag::DATE_TIME => {
            fixed(11)?;
            let mut bytes = [0u8; 11];
            bytes.copy_from_slice(data);
            Value::DateTime(bytes)
        }
        tag::RESOLUTION => {
            fixed(9)?;
            Value::Resolution {
                x: be_i32(&data[..4]),
                y: be_i32(&data[4..8]),
                units: i8::from_be_bytes([data[8]]),
            }
        }
        tag::RANGE_OF_INTEGER => {
            fixed(8)?;
            Value::Range {
                lower: be_i32(&data[..4]),
                upper: be_i32(&data[4..]),
            }
        }
        tag::TEXT_WITH_LANGUAGE | tag::NAME_WITH_LANGUAGE => {
            let mut inner = Reader {
                input: data,
                pos: 0,
            };
            let language_len = usize::from(inner.u16()?);
            let language = inner.string(language_len)?;
            let value_len = usize::from(inner.u16()?);
            let value = inner.string(value_len)?;
            if inner.pos != data.len() {
                return Err(DecodeError("value has the wrong length for its type"));
            }
            if value_tag == tag::TEXT_WITH_LANGUAGE {
                Value::TextWithLanguage {
                    language,
                    text: value,
                }
            } else {
                Value::NameWithLanguage {
                    language,
                    name: value,
                }
            }
        }
        tag::TEXT => Value::Text(text(data)),
        tag::NAME => Value::Name(text(data)),
        tag::KEYWORD => Value::Keyword(text(data)),
        tag::URI => Value::Uri(text(data)),
        tag::URI_SCHEME => Value::UriScheme(text(data)),
        tag::CHARSET => Value::Charset(text(data)),
        tag::NATURAL_LANGUAGE => Value::NaturalLanguage(text(data)),
        tag::MIME_MEDIA_TYPE => Value::MimeType(text(data)),
        tag::BEGIN_COLLECTION => Value::Collection(decode_collection(reader, depth)?),
        tag::END_COLLECTION | tag::MEMBER_ATTR_NAME => {
            return Err(DecodeError("collection syntax outside a collection"));
        }
        0x10..=0x1F => Value::OutOfBand(value_tag),
        _ => Value::Other {
            tag: value_tag,
            data: data.to_vec(),
        },
    })
}

fn decode_collection(reader: &mut Reader<'_>, depth: usize) -> Result<Vec<Attribute>, DecodeError> {
    if depth >= MAX_DEPTH {
        return Err(DecodeError("collections are nested too deeply"));
    }
    let mut members: Vec<Attribute> = Vec::new();
    loop {
        let value_tag = reader.u8()?;
        if value_tag < 0x10 {
            return Err(DecodeError("collection is not terminated"));
        }
        let name_len = usize::from(reader.u16()?);
        // Member values carry no name; tolerate one but ignore it.
        reader.take(name_len)?;
        match value_tag {
            tag::END_COLLECTION => {
                let len = usize::from(reader.u16()?);
                reader.take(len)?;
                return Ok(members);
            }
            tag::MEMBER_ATTR_NAME => {
                let len = usize::from(reader.u16()?);
                let name = reader.string(len)?;
                members.push(Attribute {
                    name,
                    values: Vec::new(),
                });
            }
            _ => {
                let value = decode_value(reader, value_tag, depth + 1)?;
                members
                    .last_mut()
                    .ok_or(DecodeError("collection value without a member name"))?
                    .values
                    .push(value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Message {
        Message {
            version: (2, 0),
            code: 0x0002,
            request_id: 7,
            groups: vec![
                Group {
                    tag: group::OPERATION,
                    attributes: vec![
                        Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
                        Attribute::new(
                            "attributes-natural-language",
                            Value::NaturalLanguage("en".into()),
                        ),
                        Attribute::new("job-name", Value::Name("面单 \"1\"".into())),
                        Attribute::with_values(
                            "requested-attributes",
                            vec![
                                Value::Keyword("printer-name".into()),
                                Value::Keyword("media-col-database".into()),
                            ],
                        ),
                    ],
                },
                Group {
                    tag: group::JOB,
                    attributes: vec![
                        Attribute::new("copies", Value::Integer(-3)),
                        Attribute::new("orientation-requested", Value::Enum(4)),
                        Attribute::new("page-ranges", Value::Range { lower: 1, upper: 3 }),
                        Attribute::new(
                            "printer-resolution",
                            Value::Resolution {
                                x: 600,
                                y: 300,
                                units: DOTS_PER_INCH,
                            },
                        ),
                        Attribute::new("x-flag", Value::Boolean(true)),
                        Attribute::new(
                            "x-text",
                            Value::TextWithLanguage {
                                language: "zh-cn".into(),
                                text: "混沌".into(),
                            },
                        ),
                        // no-value
                        Attribute::new("x-oob", Value::OutOfBand(0x13)),
                        Attribute::new(
                            "media-col",
                            Value::Collection(vec![
                                Attribute::new(
                                    "media-size",
                                    Value::Collection(vec![
                                        Attribute::new("x-dimension", Value::Integer(21000)),
                                        Attribute::new("y-dimension", Value::Integer(29700)),
                                    ]),
                                ),
                                Attribute::with_values(
                                    "media-source",
                                    vec![
                                        Value::Keyword("tray-1".into()),
                                        Value::Keyword("auto".into()),
                                    ],
                                ),
                            ]),
                        ),
                    ],
                },
            ],
        }
    }

    #[test]
    fn round_trips_every_value_type() {
        let message = sample();
        let mut bytes = message.encode().unwrap();
        let header_len = bytes.len();
        bytes.extend_from_slice(b"%PDF-");
        let (decoded, offset) = Message::decode(&bytes).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(offset, header_len);
        assert_eq!(&bytes[offset..], b"%PDF-");
    }

    #[test]
    fn encodes_the_rfc_8010_wire_format() {
        let message = Message {
            version: (2, 0),
            code: 0x000B,
            request_id: 1,
            groups: vec![Group {
                tag: group::OPERATION,
                attributes: vec![
                    Attribute::new("attributes-charset", Value::Charset("utf-8".into())),
                    Attribute::with_values(
                        "requested-attributes",
                        vec![Value::Keyword("a".into()), Value::Keyword("bc".into())],
                    ),
                    Attribute::new(
                        "media-col",
                        Value::Collection(vec![Attribute::new("x", Value::Integer(5))]),
                    ),
                ],
            }],
        };
        let mut expected = vec![2, 0, 0x00, 0x0B, 0, 0, 0, 1, 0x01];
        expected.extend_from_slice(&[0x47, 0, 18]);
        expected.extend_from_slice(b"attributes-charset");
        expected.extend_from_slice(&[0, 5]);
        expected.extend_from_slice(b"utf-8");
        expected.extend_from_slice(&[0x44, 0, 20]);
        expected.extend_from_slice(b"requested-attributes");
        expected.extend_from_slice(&[0, 1, b'a', 0x44, 0, 0, 0, 2, b'b', b'c']);
        expected.extend_from_slice(&[0x34, 0, 9]);
        expected.extend_from_slice(b"media-col");
        expected.extend_from_slice(&[0, 0, 0x4A, 0, 0, 0, 1, b'x']);
        expected.extend_from_slice(&[0x21, 0, 0, 0, 4, 0, 0, 0, 5]);
        expected.extend_from_slice(&[0x37, 0, 0, 0, 0, 0x03]);
        assert_eq!(message.encode().unwrap(), expected);
    }

    #[test]
    fn rejects_truncated_and_malformed_input() {
        let bytes = sample().encode().unwrap();
        for len in 0..bytes.len() {
            assert!(Message::decode(&bytes[..len]).is_err(), "prefix {len}");
        }
        // Integer with a 2-byte value.
        let bad = [
            2, 0, 0, 0, 0, 0, 0, 1, 0x01, 0x21, 0, 1, b'n', 0, 2, 0, 0, 0x03,
        ];
        assert!(Message::decode(&bad).is_err());
        // Additional value (empty name) before any attribute.
        let bad = [
            2, 0, 0, 0, 0, 0, 0, 1, 0x01, 0x21, 0, 0, 0, 4, 0, 0, 0, 1, 0x03,
        ];
        assert!(Message::decode(&bad).is_err());
    }

    #[test]
    fn keeps_unknown_value_types() {
        let bytes = [
            2, 0, 0, 0, 0, 0, 0, 1, 0x04, 0x38, 0, 1, b'z', 0, 2, 9, 9, 0x03,
        ];
        let (message, _) = Message::decode(&bytes).unwrap();
        assert_eq!(
            message.attribute(group::PRINTER, "z").unwrap().values,
            vec![Value::Other {
                tag: 0x38,
                data: vec![9, 9]
            }]
        );
    }

    #[test]
    fn refuses_deep_nesting() {
        let mut value = Value::Integer(1);
        for _ in 0..=MAX_DEPTH {
            value = Value::Collection(vec![Attribute::new("m", value)]);
        }
        let message = Message {
            version: (2, 0),
            code: 0,
            request_id: 1,
            groups: vec![Group {
                tag: group::JOB,
                attributes: vec![Attribute::new("deep", value)],
            }],
        };
        assert!(message.encode().is_err());
    }

    #[test]
    fn rejects_values_longer_than_the_length_field() {
        let message = Message {
            version: (2, 0),
            code: 0,
            request_id: 1,
            groups: vec![Group {
                tag: group::JOB,
                attributes: vec![Attribute::new("x", Value::Text("a".repeat(70_000)))],
            }],
        };
        assert!(message.encode().is_err());
    }
}
