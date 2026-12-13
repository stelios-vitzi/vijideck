//! Value types, their text, and the form in which the user edits them.
use crate::registry::{native::Value, quoted, value_name, writable};
use windows_sys::Win32::System::Registry::{
    REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
};

/// The types offered for new values.
pub const KINDS: [u32; 6] = [
    REG_SZ,
    REG_EXPAND_SZ,
    REG_MULTI_SZ,
    REG_DWORD,
    REG_QWORD,
    REG_BINARY,
];

/// Larger data is not offered for editing as bytes.
const BYTES_LIMIT: usize = 16 * 1024;
/// How many characters of the data the lists show.
const PREVIEW: usize = 200;

pub fn kind_name(kind: u32) -> String {
    const NAMES: [&str; 12] = [
        "REG_NONE",
        "REG_SZ",
        "REG_EXPAND_SZ",
        "REG_BINARY",
        "REG_DWORD",
        "REG_DWORD_BIG_ENDIAN",
        "REG_LINK",
        "REG_MULTI_SZ",
        "REG_RESOURCE_LIST",
        "REG_FULL_RESOURCE_DESCRIPTOR",
        "REG_RESOURCE_REQUIREMENTS_LIST",
        "REG_QWORD",
    ];
    NAMES
        .get(kind as usize)
        .map_or_else(|| format!("Type 0x{kind:x}"), |name| (*name).into())
}

pub fn kind_label(kind: u32) -> &'static str {
    match kind {
        REG_SZ => "Text",
        REG_EXPAND_SZ => "Text with %variables%",
        REG_MULTI_SZ => "List of texts",
        REG_DWORD => "Number (32-bit)",
        REG_QWORD => "Number (64-bit)",
        REG_BINARY => "Binary data",
        _ => "Other data",
    }
}

/// The texts of a string or list value, or `None` when the data is not well formed
/// and must be handled as bytes.
fn texts(value: &Value) -> Option<Vec<String>> {
    let (pairs, []) = value.data.as_chunks::<2>() else {
        return None;
    };
    let units: Vec<_> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let text = String::from_utf16(&units).ok()?;
    // Some programs leave out the terminators, and others write more of them.
    let text = text.trim_end_matches('\0');
    match value.kind {
        REG_SZ | REG_EXPAND_SZ => (!text.contains('\0')).then(|| vec![text.into()]),
        REG_MULTI_SZ if text.is_empty() => Some(Vec::new()),
        REG_MULTI_SZ => {
            let items: Vec<_> = text.split('\0').map(str::to_owned).collect();
            let odd = |item: &String| item.is_empty() || item.contains(['\n', '\r']);
            (!items.iter().any(odd)).then_some(items)
        }
        _ => None,
    }
}

fn number(value: &Value) -> Option<u64> {
    match value.kind {
        REG_DWORD => Some(u32::from_le_bytes(value.data.as_slice().try_into().ok()?).into()),
        REG_QWORD => Some(u64::from_le_bytes(value.data.as_slice().try_into().ok()?)),
        _ => None,
    }
}

/// Data that is neither text nor a number is returned as it is.
fn readable(value: &Value) -> Result<String, &[u8]> {
    if let Some(number) = number(value) {
        let digits = value.data.len() * 2;
        return Ok(format!("0x{number:0digits$x} ({number})"));
    }
    texts(value)
        .map(|texts| texts.join(" | "))
        .ok_or(&value.data)
}

fn hex(bytes: &[u8]) -> String {
    let bytes: Vec<_> = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    bytes.join(" ")
}

/// All of the data as text, to search in.
pub fn full_text(value: &Value) -> String {
    readable(value).unwrap_or_else(hex)
}

/// One line with the start of the data.
pub fn preview(value: &Value) -> String {
    if value.data.is_empty() {
        return "(empty)".into();
    }
    let text = readable(value).unwrap_or_else(|bytes| {
        // A little more than fits, so that the line ends with the dots below.
        hex(&bytes[..bytes.len().min(PREVIEW / 3 + 2)])
    });
    let mut characters = text.chars();
    let mut line: String = characters
        .by_ref()
        .take(PREVIEW)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if characters.next().is_some() {
        line.push('…');
    }
    line
}

/// Data while the user edits it.
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    Text(String),
    /// One text per line.
    Lines(String),
    Number {
        text: String,
        hex: bool,
        wide: bool,
    },
    Bytes(String),
}

impl Draft {
    pub fn empty(kind: u32) -> Self {
        match kind {
            REG_SZ | REG_EXPAND_SZ => Self::Text(String::new()),
            REG_MULTI_SZ => Self::Lines(String::new()),
            REG_DWORD | REG_QWORD => Self::Number {
                text: "0".into(),
                hex: true,
                wide: kind == REG_QWORD,
            },
            _ => Self::Bytes(String::new()),
        }
    }

    /// `None` when the data is too large to edit here.
    pub fn new(value: &Value) -> Option<Self> {
        if let Some(number) = number(value) {
            return Some(Self::Number {
                text: format!("{number:x}"),
                hex: true,
                wide: value.kind == REG_QWORD,
            });
        }
        if let Some(texts) = texts(value) {
            return Some(if value.kind == REG_MULTI_SZ {
                Self::Lines(texts.join("\n"))
            } else {
                Self::Text(texts.concat())
            });
        }
        (value.data.len() <= BYTES_LIMIT).then(|| {
            let lines: Vec<_> = value.data.chunks(16).map(hex).collect();
            Self::Bytes(lines.join("\n"))
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let terminated = |text: &str| -> Vec<u8> {
            let units = text.encode_utf16().chain(Some(0));
            units.flat_map(u16::to_le_bytes).collect()
        };
        match self {
            Self::Text(text) | Self::Lines(text) if text.contains('\0') => {
                Err("The text contains a character that cannot be used.".into())
            }
            Self::Text(text) => Ok(terminated(text)),
            Self::Lines(text) => {
                let lines = text.lines().filter(|line| !line.is_empty());
                let mut data: Vec<u8> = lines.flat_map(terminated).collect();
                data.extend([0, 0]);
                Ok(data)
            }
            Self::Number { wide, .. } => {
                let number = self.number().ok_or("Enter a valid number.")?;
                if *wide {
                    return Ok(number.to_le_bytes().into());
                }
                u32::try_from(number)
                    .map(|number| number.to_le_bytes().into())
                    .map_err(|_| "The number is too large for 32 bits.".into())
            }
            Self::Bytes(text) => {
                let digits: Vec<_> = text
                    .chars()
                    .filter(|c| !c.is_whitespace() && *c != ',')
                    .map(|c| c.to_digit(16).map(|digit| digit as u8))
                    .collect::<Option<_>>()
                    .ok_or("Use only the digits 0–9 and a–f.")?;
                let (pairs, []) = digits.as_chunks::<2>() else {
                    return Err("Each byte needs two digits.".into());
                };
                Ok(pairs.iter().map(|[high, low]| high << 4 | low).collect())
            }
        }
    }

    fn number(&self) -> Option<u64> {
        let Self::Number { text, hex, .. } = self else {
            return None;
        };
        let text = text.trim();
        // Parsing would also accept a sign.
        if text.starts_with('+') {
            return None;
        }
        if *hex {
            let digits = text
                .strip_prefix("0x")
                .or_else(|| text.strip_prefix("0X"))
                .unwrap_or(text);
            u64::from_str_radix(digits, 16).ok()
        } else {
            text.parse().ok()
        }
    }

    /// Switches between hexadecimal and decimal, keeping the number.
    pub fn set_hex(&mut self, on: bool) {
        let number = self.number();
        if let Self::Number { text, hex, .. } = self
            && *hex != on
        {
            *hex = on;
            if let Some(number) = number {
                *text = if on {
                    format!("{number:x}")
                } else {
                    number.to_string()
                };
            }
        }
    }
}

/// The line of a value in a `.reg` file. `None` when its name cannot be written.
pub fn reg_line(value: &Value) -> Option<String> {
    let name = value_name(&value.name).ok()?;
    let data = if value.kind == REG_SZ
        && let Some([text]) = texts(value).as_deref()
        && writable(text).is_ok()
        // Only text that comes back as exactly the same data.
        && Draft::Text(text.clone()).encode().as_ref() == Ok(&value.data)
    {
        quoted(text)
    } else if value.kind == REG_DWORD
        && let Some(number) = number(value)
    {
        format!("dword:{number:08x}")
    } else {
        let kind = match value.kind {
            REG_BINARY => String::new(),
            kind => format!("({kind:x})"),
        };
        format!("hex{kind}:{}", hex(&value.data).replace(' ', ","))
    };
    Some(format!("{name}={data}\r\n"))
}
