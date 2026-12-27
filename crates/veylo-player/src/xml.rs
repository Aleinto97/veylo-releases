//! A small XML reader, for what comes from the network: DASH manifests and
//! TTML subtitles.

use crate::{PlayerError, Result};

/// A name without its prefix.
pub(crate) fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

#[derive(Debug, PartialEq)]
pub(crate) enum XmlEvent {
    Start {
        name: String,
        attrs: Vec<(String, String)>,
        self_closing: bool,
    },
    End(String),
    Text(String),
}

/// Reads one event after the other. What cannot be read is an error; nothing
/// is ever loaded or expanded from elsewhere.
pub(crate) struct XmlScanner<'a> {
    input: &'a str,
    pos: usize,
    /// Text of spaces alone is told too.
    spaces: bool,
}

impl<'a> XmlScanner<'a> {
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            spaces: false,
        }
    }

    /// For a document of text, where a space between two words counts.
    pub fn with_spaces(input: &'a str) -> Self {
        Self {
            spaces: true,
            ..Self::new(input)
        }
    }

    fn remaining(&self) -> &'a str {
        &self.input[self.pos..]
    }

    pub fn next_event(&mut self) -> Result<Option<XmlEvent>> {
        loop {
            let rem = self.remaining();
            if rem.is_empty() {
                return Ok(None);
            }
            if !rem.starts_with('<') {
                let next_lt = rem.find('<').unwrap_or(rem.len());
                let raw = &rem[..next_lt];
                self.pos += next_lt;
                if !self.spaces && raw.trim().is_empty() {
                    continue;
                }
                return Ok(Some(XmlEvent::Text(unescape_xml(raw))));
            }

            if let Some(rest) = rem.strip_prefix("<!--") {
                let end = rest
                    .find("-->")
                    .ok_or_else(|| PlayerError::Demux("unterminated XML comment".into()))?;
                self.pos += 4 + end + 3;
                continue;
            }
            if let Some(rest) = rem.strip_prefix("<![CDATA[") {
                let end = rest
                    .find("]]>")
                    .ok_or_else(|| PlayerError::Demux("unterminated CDATA section".into()))?;
                let text = rest[..end].to_string();
                self.pos += 9 + end + 3;
                return Ok(Some(XmlEvent::Text(text)));
            }
            if let Some(rest) = rem.strip_prefix("<?") {
                let end = rest
                    .find("?>")
                    .ok_or_else(|| PlayerError::Demux("unterminated XML declaration".into()))?;
                self.pos += 2 + end + 2;
                continue;
            }
            if let Some(rest) = rem.strip_prefix("<!") {
                // Skip simple declarations such as <!DOCTYPE ...> without expanding entities.
                let end = rest
                    .find('>')
                    .ok_or_else(|| PlayerError::Demux("unterminated XML declaration".into()))?;
                self.pos += 2 + end + 1;
                continue;
            }
            if rem.starts_with("</") {
                self.pos += 2;
                self.skip_ws();
                let name = self.read_name()?;
                self.skip_ws();
                if !self.consume('>') {
                    return Err(PlayerError::Demux(format!(
                        "expected '>' after closing tag </{name}>"
                    )));
                }
                return Ok(Some(XmlEvent::End(name)));
            }

            // Start or self-closing tag.
            self.pos += 1;
            let name = self.read_name()?;
            let mut attrs = Vec::new();
            let self_closing = loop {
                self.skip_ws();
                let r = self.remaining();
                if r.is_empty() {
                    return Err(PlayerError::Demux(format!(
                        "unterminated start tag <{name}>"
                    )));
                }
                if r.starts_with("/>") {
                    self.pos += 2;
                    break true;
                }
                if r.starts_with('>') {
                    self.pos += 1;
                    break false;
                }
                let attr_name = self.read_name()?;
                self.skip_ws();
                if !self.consume('=') {
                    return Err(PlayerError::Demux(format!(
                        "expected '=' after attribute {attr_name} in <{name}>"
                    )));
                }
                self.skip_ws();
                let attr_val = self.read_attr_value()?;
                attrs.push((attr_name, attr_val));
            };

            return Ok(Some(XmlEvent::Start {
                name,
                attrs,
                self_closing,
            }));
        }
    }

    fn skip_ws(&mut self) {
        let rem = self.remaining();
        let skipped = rem
            .find(|c: char| !matches!(c, ' ' | '\t' | '\r' | '\n'))
            .unwrap_or(rem.len());
        self.pos += skipped;
    }

    fn consume(&mut self, ch: char) -> bool {
        if self.remaining().starts_with(ch) {
            self.pos += ch.len_utf8();
            true
        } else {
            false
        }
    }

    fn read_name(&mut self) -> Result<String> {
        let rem = self.remaining();
        let len = rem
            .find(|c: char| c.is_whitespace() || matches!(c, '>' | '/' | '=' | '<' | '"' | '\''))
            .unwrap_or(rem.len());
        if len == 0 {
            return Err(PlayerError::Demux(
                "expected XML tag or attribute name".into(),
            ));
        }
        let name = rem[..len].to_string();
        self.pos += len;
        Ok(name)
    }

    fn read_attr_value(&mut self) -> Result<String> {
        let rem = self.remaining();
        let quote = rem
            .chars()
            .next()
            .filter(|c| matches!(c, '"' | '\''))
            .ok_or_else(|| PlayerError::Demux("expected quoted XML attribute value".into()))?;
        let after_quote = &rem[quote.len_utf8()..];
        let end = after_quote
            .find(quote)
            .ok_or_else(|| PlayerError::Demux("unterminated XML attribute value".into()))?;
        let raw = &after_quote[..end];
        self.pos += quote.len_utf8() + end + quote.len_utf8();
        Ok(unescape_xml(raw))
    }
}

fn unescape_xml(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            out.push_str(after);
            return out;
        };
        let entity = &after[..semi];
        rest = &after[semi + 1..];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            e if e.starts_with('#') => {
                if let Some(ch) = e[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
    }
    out.push_str(rest);
    out
}
