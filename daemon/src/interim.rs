//! The text heard so far while the user is still speaking.
//!
//! The daemon reads the growing recording again from its head. `agreed_beginning` is a port of
//! `agreed_beginning()` in `tools/common/transcript.cpp` of speech.cpp
//! (https://github.com/nyosegawa/speech.cpp, commit 1b4b06c, MIT licence).

use std::fmt;

use crate::audio::TARGET_RATE;

const RATE: usize = TARGET_RATE as usize;
/// A recording longer than this is not read again.
const LONGEST: usize = 60 * RATE;
const SHORT: usize = 20 * RATE;
const STEP_SHORT: usize = RATE;
const STEP_LONG: usize = 2 * RATE;

/// Python's `str.isspace`, which speech.cpp's `python_space` follows.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// A script written without spaces between words: Han, Hiragana and Katakana with their blocks of radicals, symbols,
/// punctuation and full-width forms.
fn unspaced(c: char) -> bool {
    matches!(u32::from(c),
        0x2E80..=0x2FDF | 0x3000..=0x30FF | 0x31F0..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x1AFF0..=0x1B16F | 0x20000..=0x323AF)
}

/// A mark that ends a sentence or a phrase.
fn closing_mark(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '?'
            | '!'
            | '\u{2026}'
            | '\u{3001}'
            | '\u{3002}'
            | '\u{FF01}'
            | '\u{FF0C}'
            | '\u{FF0E}'
            | '\u{FF1A}'
            | '\u{FF1B}'
            | '\u{FF1F}'
    )
}

fn in_word(c: char) -> bool {
    !is_space(c) && !unspaced(c)
}

fn closing(c: char) -> bool {
    is_space(c) || closing_mark(c)
}

/// The beginning that two readings of the beginning of one recording agree on, `previous` read from less audio than
/// `latest`: the characters both begin with, back to the end of the last word both have whole where the script puts
/// spaces between words, so that a word that the end of the shorter audio cut is not taken as agreed; and where that is
/// all of `latest`, only up to the last mark or space before the end, since the end of the audio closes whatever was
/// said last. The result is a prefix of both.
pub fn agreed_beginning<'a>(previous: &'a str, latest: &str) -> &'a str {
    let mut n = previous
        .chars()
        .zip(latest.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len_utf8())
        .sum::<usize>();
    let back = |n: &mut usize, drop: fn(char) -> bool| {
        while let Some(c) = previous[..*n].chars().next_back() {
            if !drop(c) {
                break;
            }
            *n -= c.len_utf8();
        }
    };
    let ends_here = n == latest.len();
    let cuts_a_word = previous[..n].chars().next_back().is_some_and(in_word)
        && (previous[n..].chars().next().is_some_and(in_word)
            || latest[n..].chars().next().is_some_and(in_word));
    if cuts_a_word {
        back(&mut n, in_word);
    }
    if ends_here {
        back(&mut n, closing);
        back(&mut n, |c| !closing(c));
    }
    &previous[..n]
}

/// What the daemon keeps of the readings of one recording; the text itself is never printed.
#[derive(Default)]
pub struct Interim {
    last_len: usize,
    previous: String,
}

impl fmt::Debug for Interim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Interim({} samples, {} bytes)",
            self.last_len,
            self.previous.len()
        )
    }
}

impl Interim {
    /// Whether a reading of `samples_now` samples (16 kHz) is due: the recording is not too long and has grown enough
    /// since the last reading began.
    pub fn due(&self, samples_now: usize) -> bool {
        let step = if samples_now <= SHORT {
            STEP_SHORT
        } else {
            STEP_LONG
        };
        samples_now <= LONGEST && samples_now.saturating_sub(self.last_len) >= step
    }

    /// Whether `latest` is not the text the last reading gave.
    pub fn is_new(&self, latest: &str) -> bool {
        self.previous != latest
    }

    /// A reading of `samples` samples begins.
    pub fn begin(&mut self, samples: usize) {
        self.last_len = samples;
    }

    /// A reading finished with `latest`. Returns the part it agrees on with the reading before, and the rest of it.
    pub fn heard(&mut self, latest: String) -> (String, String) {
        let stable = agreed_beginning(&self.previous, &latest).len();
        let tail = latest[stable..].to_owned();
        let stable = latest[..stable].to_owned();
        self.previous = latest;
        (stable, tail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agreed(previous: &str, latest: &str) -> String {
        agreed_beginning(previous, latest).to_owned()
    }

    #[test]
    fn identical_readings_agree_up_to_the_last_mark_or_space_before_the_end() {
        assert_eq!(
            agreed("ask not what your country", "ask not what your country"),
            "ask not what your "
        );
        assert_eq!(agreed("Hello, world", "Hello, world"), "Hello, ");
        assert_eq!(
            agreed(
                "ask not what your country can do for you.",
                "ask not what your country can do for you."
            ),
            "ask not what your country can do for "
        );
        assert_eq!(agreed("done. ", "done. "), "");
    }

    #[test]
    fn a_word_that_the_shorter_audio_cut_is_not_agreed() {
        assert_eq!(
            agreed("ask not what your coun", "ask not what your country can do"),
            "ask not what your "
        );
        assert_eq!(
            agreed("ask not what your country", "ask not what your country can"),
            "ask not what your country"
        );
    }

    #[test]
    fn a_word_that_both_end_whole_is_agreed_when_the_later_goes_on() {
        assert_eq!(agreed("ask not what", "ask not what your"), "ask not what");
    }

    #[test]
    fn a_changed_word_ends_the_agreement_before_it() {
        assert_eq!(
            agreed("ask not what you", "ask not what your country"),
            "ask not what "
        );
        assert_eq!(agreed("hello there world", "hello where world"), "hello ");
    }

    #[test]
    fn the_end_of_the_later_reading_backs_off_to_a_mark_or_space() {
        assert_eq!(agreed("ask not what your country can", "ask not"), "ask ");
        assert_eq!(agreed("one two three", "one two three"), "one two ");
    }

    #[test]
    fn japanese_has_no_word_to_cut_but_the_end_is_still_open() {
        assert_eq!(
            agreed("今日は天気がよ", "今日は天気がよいので散歩に行く"),
            "今日は天気がよ"
        );
        assert_eq!(
            agreed("今日は天気がよい", "今日は天気がいい"),
            "今日は天気が"
        );
        assert_eq!(
            agreed("今日は、天気がよい", "今日は、天気がよい"),
            "今日は、"
        );
        assert_eq!(agreed("今日は天気がよい。", "今日は天気がよい。"), "");
    }

    #[test]
    fn digits_and_latin_inside_japanese_count_as_words() {
        assert_eq!(agreed("価格は100", "価格は1000円です"), "価格は");
        assert_eq!(agreed("AIモデル", "AIモデルを使う"), "AIモデル");
    }

    #[test]
    fn nothing_agreed_and_empty_readings() {
        assert_eq!(agreed("", "abc"), "");
        assert_eq!(agreed("abc", ""), "");
        assert_eq!(agreed("", ""), "");
        assert_eq!(agreed("abc", "xyz"), "");
    }

    #[test]
    fn the_cut_lands_on_a_character_boundary() {
        for (a, b) in [
            ("あいう", "あいえ"),
            ("あ", "い"),
            ("é é", "é è"),
            ("aé", "aè"),
        ] {
            let agreed = agreed_beginning(a, b);
            assert!(a.starts_with(agreed) && b.starts_with(agreed));
        }
    }

    #[test]
    fn a_reading_is_due_after_a_second_of_new_audio_until_twenty_seconds_then_after_two() {
        let mut interim = Interim::default();
        assert!(!interim.due(RATE - 1));
        assert!(interim.due(RATE));
        interim.begin(RATE);
        assert!(!interim.due(2 * RATE - 1));
        assert!(interim.due(2 * RATE));
        interim.begin(20 * RATE);
        assert!(!interim.due(21 * RATE));
        assert!(!interim.due(22 * RATE - 1));
        assert!(interim.due(22 * RATE));
    }

    #[test]
    fn no_reading_is_due_beyond_a_minute() {
        let interim = Interim::default();
        assert!(interim.due(60 * RATE));
        assert!(!interim.due(60 * RATE + 1));
    }

    #[test]
    fn the_first_reading_is_all_tail_and_the_next_agrees_with_it() {
        let mut interim = Interim::default();
        assert_eq!(
            interim.heard("ask not what".into()),
            (String::new(), "ask not what".into())
        );
        assert_eq!(
            interim.heard("ask not what your country".into()),
            ("ask not what".into(), " your country".into())
        );
        assert_eq!(
            interim.heard("ask not what your country can do".into()),
            ("ask not what your country".into(), " can do".into())
        );
    }

    #[test]
    fn debug_does_not_print_the_text() {
        let mut interim = Interim::default();
        interim.heard("secret words".into());
        assert!(!format!("{interim:?}").contains("secret"));
    }
}
