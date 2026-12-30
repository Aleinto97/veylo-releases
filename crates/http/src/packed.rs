//! Answers asked for compressed. A catalog or a series' details are text that shrinks four to six
//! times, and on a slow line that is the wait.

use reqwest::{header, RequestBuilder, Response};
use veylo_base::inflate;

/// A whole answer as it came: compressed when the server could.
pub struct Packed(Vec<u8>);

/// Asks for the answer compressed. Never for a film's bytes: a range of those is a range of the
/// file, not of its compressed copy.
pub fn ask(request: RequestBuilder) -> RequestBuilder {
    request.header(header::ACCEPT_ENCODING, "gzip")
}

/// The body of an answer to [`ask`], at most `limit` bytes of it as sent.
pub async fn read(mut response: Response, limit: usize) -> Option<Packed> {
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return None;
    }
    let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0) as usize);
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > limit {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(Packed(bytes))
}

impl Packed {
    /// Bytes [`Packed::as_sent`] gave, kept somewhere in between.
    pub fn from_kept(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
    pub fn as_sent(&self) -> &[u8] {
        &self.0
    }
    /// The answer itself, unless it is more than `limit` bytes or damaged.
    pub fn open(self, limit: usize) -> Option<Vec<u8>> {
        // No text starts like this, so what was sent says itself how.
        if !self.0.starts_with(&[0x1f, 0x8b]) {
            return (self.0.len() <= limit).then_some(self.0);
        }
        inflate::gzip(&self.0, limit)
    }
}

/// Whether a JSON text holds more values than any real answer: each takes some thirty bytes once
/// read, so that a few kilobytes on the line (four million zeros, compressed) would fill a
/// television's memory. Counted without reading it, from what stands between values.
pub fn is_overgrown(text: &[u8]) -> bool {
    const MOST: usize = 600_000;
    let between = |b: &&u8| matches!(**b, b',' | b'[' | b'{');
    // (Commas inside of words count too: an answer of 2 MB of prose has a tenth of these.)
    text.len() > MOST && text.iter().filter(between).count() > MOST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_of_nothing_but_values_is_refused() {
        assert!(is_overgrown(
            format!("[{}0]", "0,".repeat(1_000_000)).as_bytes()
        ));
        let film = r#"{"id":"tt0000001","name":"A film, with commas","genres":["Drama","Crime"]},"#;
        assert!(!is_overgrown(film.repeat(20_000).as_bytes()));
    }

    #[test]
    fn an_answer_opens_whether_it_was_compressed_or_not() {
        let text = br#"{"meta":{"name":"Il gattopardo"}}"#.repeat(40);
        let packed = inflate::to_gzip(&text);
        assert!(packed.len() < text.len() / 5);
        assert_eq!(Packed(packed).open(1 << 20).unwrap(), text);
        assert_eq!(Packed(text.clone()).open(1 << 20).unwrap(), text);
    }

    #[test]
    fn a_small_answer_that_opens_into_a_huge_one_is_refused() {
        let bomb = inflate::to_gzip(&vec![b' '; 4 << 20]);
        assert!(bomb.len() < 64 << 10);
        assert!(Packed(bomb.clone()).open(1 << 20).is_none());
        assert_eq!(Packed(bomb).open(4 << 20).unwrap().len(), 4 << 20);
        assert!(Packed(text_over(64)).open(63).is_none());
    }
    fn text_over(n: usize) -> Vec<u8> {
        vec![b'a'; n]
    }

    #[test]
    fn a_damaged_answer_is_none() {
        let mut packed = inflate::to_gzip(b"a story cut short by the line going down");
        packed.truncate(packed.len() / 2);
        assert!(Packed(packed).open(1 << 20).is_none());
    }
}
