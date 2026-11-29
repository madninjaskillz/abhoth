//! Sentence chunks for streamed TTS: model tokens come in, whole sentences go out as soon as
//! they end, so the first sentence is spoken while the rest is still being written. The first
//! chunk may also end at a comma once it is long enough (a sooner first sound).

const ABBREV: [&str; 9] = ["mr", "mrs", "ms", "dr", "st", "vs", "etc", "e.g", "i.e"];

pub struct Chunker {
    buf: String,
    sent: usize,
    /// The first chunk may end at a comma after this many characters (0 = never).
    pub first_comma_after: usize,
    /// Very long runs without an end are cut at a space after this many characters.
    pub max_chars: usize,
}

impl Default for Chunker {
    fn default() -> Self {
        Self {
            buf: String::new(),
            sent: 0,
            first_comma_after: 30,
            max_chars: 220,
        }
    }
}

impl Chunker {
    /// Add text; returns the chunks that are now complete.
    pub fn push(&mut self, t: &str) -> Vec<String> {
        self.buf.push_str(t);
        let mut out = Vec::new();
        while let Some(end) = self.boundary() {
            let s: String = self.buf[..end].trim().to_string();
            self.buf.drain(..end);
            if !s.is_empty() {
                self.sent += 1;
                out.push(s);
            }
        }
        out
    }

    /// What is left at the end of the stream.
    pub fn finish(&mut self) -> Option<String> {
        let s = self.buf.trim().to_string();
        self.buf.clear();
        (!s.is_empty()).then(|| {
            self.sent += 1;
            s
        })
    }

    fn boundary(&self) -> Option<usize> {
        let b = &self.buf;
        let chars: Vec<(usize, char)> = b.char_indices().collect();
        for (k, &(i, c)) in chars.iter().enumerate() {
            let next = chars.get(k + 1).map(|x| x.1);
            let end = i + c.len_utf8();
            match c {
                '\n' => return Some(end),
                '.' | '!' | '?' | ';' | ':' => {
                    // needs what follows to be known: a space (or a closing quote then space)
                    let n = next?;
                    if !n.is_whitespace() && n != '"' && n != '\'' && n != ')' {
                        continue;
                    }
                    if c == '.' {
                        let word: String = b[..i]
                            .rsplit(|ch: char| ch.is_whitespace())
                            .next()
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if ABBREV.contains(&word.as_str())
                            || (word.len() == 1 && word.chars().all(|x| x.is_ascii_alphabetic()))
                            || word.chars().all(|x| x.is_ascii_digit())
                                && !word.is_empty()
                                && n != ' '
                        {
                            continue;
                        }
                    }
                    if b[..end].trim().chars().count() < 2 {
                        continue;
                    }
                    return Some(end);
                }
                ',' if self.sent == 0
                    && self.first_comma_after > 0
                    && b[..i].chars().count() >= self.first_comma_after
                    && next.is_some_and(char::is_whitespace) =>
                {
                    return Some(end);
                }
                _ => {}
            }
            if self.max_chars > 0 && k >= self.max_chars && c.is_whitespace() {
                return Some(end);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(parts: &[&str]) -> Vec<String> {
        let mut c = Chunker::default();
        let mut out = Vec::new();
        for p in parts {
            out.extend(c.push(p));
        }
        out.extend(c.finish());
        out
    }

    #[test]
    fn sentences_as_they_end() {
        let mut c = Chunker::default();
        assert!(c.push("The lights are").is_empty());
        assert!(
            c.push(" on.").is_empty(),
            "waits to see what follows the stop"
        );
        assert_eq!(c.push(" It's 20"), vec!["The lights are on."]);
        assert_eq!(c.push(" degrees! Anything"), vec!["It's 20 degrees!"]);
        assert_eq!(c.finish().as_deref(), Some("Anything"));
    }

    #[test]
    fn abbreviations_and_numbers_do_not_split() {
        assert_eq!(
            run(&["Dr. Who is on at 7.30 tonight. Shall I record it?"]),
            vec!["Dr. Who is on at 7.30 tonight.", "Shall I record it?"]
        );
    }

    #[test]
    fn first_chunk_may_end_at_a_comma() {
        let out = run(&["Someone is at the front door right now, holding a parcel, and waving."]);
        assert_eq!(out[0], "Someone is at the front door right now,");
        assert_eq!(out[1], "holding a parcel, and waving.");
    }
}
