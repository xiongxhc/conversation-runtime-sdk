use std::time::{Duration, Instant};

/// What a person has heard of a reply, so that an interrupted one is remembered as far as it
/// was spoken and no further.
///
/// Audio is accepted faster than it is played, so accepted text is not heard text. Playback is
/// followed by the length of the audio accepted, one utterance after another.
#[derive(Debug, Default)]
pub(super) struct SpokenReply {
    utterances: Vec<SpokenUtterance>,
}

#[derive(Debug)]
struct SpokenUtterance {
    text: String,
    starts_at: Instant,
    audio: Duration,
}

impl SpokenReply {
    pub(super) fn start_utterance(&mut self, text: &str, now: Instant) {
        let starts_at = self
            .utterances
            .last()
            .map_or(now, |last| now.max(last.starts_at + last.audio));
        self.utterances.push(SpokenUtterance {
            text: text.to_owned(),
            starts_at,
            audio: Duration::ZERO,
        });
    }

    pub(super) fn accept_audio(&mut self, audio: Duration) {
        if let Some(utterance) = self.utterances.last_mut() {
            utterance.audio += audio;
        }
    }

    /// The text played by `now`, to the end of the sentence being spoken then.
    pub(super) fn heard(&self, now: Instant) -> String {
        self.utterances
            .iter()
            .take_while(|utterance| utterance.starts_at < now)
            .map(|utterance| utterance.heard(now))
            .collect()
    }
}

impl SpokenUtterance {
    fn heard(&self, now: Instant) -> &str {
        let played = now.saturating_duration_since(self.starts_at);
        if played >= self.audio {
            return &self.text;
        }
        let share = played.as_secs_f64() / self.audio.as_secs_f64();
        let reached = (self.text.chars().count() as f64 * share) as usize;
        let mut characters = self.text.char_indices().skip(reached).peekable();
        while let Some((index, character)) = characters.next() {
            let ends_sentence = match character {
                '。' | '！' | '？' | '…' | '\n' => true,
                '.' | '!' | '?' => characters
                    .peek()
                    .is_none_or(|(_, next)| next.is_whitespace()),
                _ => false,
            };
            if ends_sentence {
                return &self.text[..index + character.len_utf8()];
            }
        }
        &self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn nothing_is_heard_before_playback_starts() {
        assert_eq!(SpokenReply::default().heard(Instant::now()), "");
    }

    #[test]
    fn an_interrupted_reply_is_heard_to_the_end_of_the_sentence_being_spoken() {
        let start = Instant::now();
        let mut reply = SpokenReply::default();
        reply.start_utterance("今天心情不好吗？想聊聊吗？我一直都在。", start);
        reply.accept_audio(10 * SECOND);

        assert_eq!(reply.heard(start + SECOND), "今天心情不好吗？");
        assert_eq!(
            reply.heard(start + 6 * SECOND),
            "今天心情不好吗？想聊聊吗？"
        );
        assert_eq!(
            reply.heard(start + 11 * SECOND),
            "今天心情不好吗？想聊聊吗？我一直都在。"
        );
    }

    #[test]
    fn a_point_inside_a_number_does_not_end_a_sentence() {
        let start = Instant::now();
        let mut reply = SpokenReply::default();
        reply.start_utterance("It is 3.5 metres. Then more.", start);
        reply.accept_audio(10 * SECOND);

        assert_eq!(reply.heard(start + SECOND), "It is 3.5 metres.");
    }

    #[test]
    fn an_utterance_accepted_early_is_not_heard_until_the_one_before_it_ends() {
        let start = Instant::now();
        let mut reply = SpokenReply::default();
        reply.start_utterance("First. ", start);
        reply.accept_audio(5 * SECOND);
        reply.start_utterance("Second.", start + SECOND);
        reply.accept_audio(5 * SECOND);

        assert_eq!(reply.heard(start + 4 * SECOND), "First.");
        assert_eq!(reply.heard(start + 6 * SECOND), "First. Second.");
    }
}
