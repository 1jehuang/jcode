//! Shared sample-clock endpointing for Terminal Jarvis and phone hands-free mode.
//! No microphone, network, transcription or desktop configuration dependencies.
use std::collections::VecDeque;

// Sample-clock deadlines cannot fire late after speech resumes.
pub(crate) const PAUSE_MS: usize = 700;
pub(crate) const COMMIT_GRACE_MS: usize = 600;
pub(crate) const HARD_LIMIT_MS: usize = 20_000;
const BASE_SPEECH_RMS: f32 = 0.018;
const MAX_ACTIVE_NOISE_FLOOR: f32 = 0.05;
const RESUME_VOICED_SAMPLES: usize = 960; // 60ms at 16kHz; ignore brief clicks during trailing silence

/// Detect speech in 16 kHz mono PCM16. Own one per listening session.
/// All timing is based on samples, independent of the input packet size.
#[derive(Default)]
pub struct Segmenter {
    pending: VecDeque<i16>,
    pre: VecDeque<i16>,
    speech_len: usize,
    voiced: usize,
    quiet: usize,
    noise_floor: f32,
    pub(crate) active: bool,
}
/// Streaming segmentation events, so transcription can start while the user speaks.
#[derive(Debug, PartialEq)]
pub enum Event {
    /// Speech onset, carrying the pre-roll and the voiced onset audio.
    Start(Vec<i16>),
    /// More audio inside the current utterance (silence tail included).
    Audio(Vec<i16>),
    /// The speaker paused. Keep the stream open during the continuation window.
    Pause,
    /// Speech continued within the window, still in the same utterance.
    Resume,
    /// A complete utterance, including its trailing silence.
    End,
    /// The length cap was reached without a natural endpoint. Clients that
    /// can submit only a single final request must not send a partial command.
    Limit,
}
impl Segmenter {
    #[cfg(test)]
    fn push(&mut self, input: &[i16]) -> Vec<Vec<i16>> {
        let mut output = Vec::new();
        let mut current = Vec::new();
        for event in self.push_stream(input) {
            match event {
                Event::Start(audio) | Event::Audio(audio) => current.extend(audio),
                Event::Pause | Event::Resume => (),
                Event::End | Event::Limit => output.push(std::mem::take(&mut current)),
            }
        }
        output
    }
    fn speech_threshold(&self) -> f32 {
        (self.noise_floor * 1.65)
            .max(self.noise_floor + 0.012)
            .max(BASE_SPEECH_RMS)
    }
    pub(super) fn is_voiced(&self, amplitude: f32) -> bool {
        amplitude >= self.speech_threshold()
    }
    /// Discard audio when suppressing the microphone, preserving ambient calibration.
    pub fn reset_utterance(&mut self) {
        self.pending.clear();
        self.pre.clear();
        self.speech_len = 0;
        self.voiced = 0;
        self.quiet = 0;
        self.active = false;
    }
    fn update_noise_floor(&mut self, frame_rms: f32, voice: bool) {
        if frame_rms < self.noise_floor {
            self.noise_floor = self.noise_floor * 0.85 + frame_rms * 0.15;
        } else if !voice {
            self.noise_floor = self.noise_floor * 0.95 + frame_rms * 0.05;
        } else {
            // Slowly adapt upward even while active so steady background noise
            // above BASE_SPEECH_RMS cannot pin the segmenter in `active` forever.
            let target = frame_rms.min(MAX_ACTIVE_NOISE_FLOOR);
            if target > self.noise_floor {
                self.noise_floor = self.noise_floor * 0.985 + target * 0.015;
            }
        }
    }
    /// Process an arbitrary chunk. An event can fall in the middle of the chunk.
    pub fn push_stream(&mut self, input: &[i16]) -> Vec<Event> {
        let mut output = Vec::new();
        for &sample in input {
            self.pending.push_back(sample);
            if self.pending.len() < 320 {
                continue;
            }
            let frame: Vec<_> = self.pending.drain(..).collect();
            let frame_rms = rms(&frame);
            let voice = self.is_voiced(frame_rms);
            self.update_noise_floor(frame_rms, voice);
            if !self.active {
                self.pre.extend(frame.iter().copied());
                while self.pre.len() > 4800 {
                    self.pre.pop_front();
                }
                self.voiced = if voice { self.voiced + 320 } else { 0 };
                if self.voiced >= 2880 {
                    self.active = true;
                    let onset: Vec<i16> = self.pre.drain(..).collect();
                    self.speech_len = onset.len();
                    output.push(Event::Start(onset));
                    self.voiced = 0;
                    self.quiet = 0;
                }
            } else {
                self.speech_len += frame.len();
                match output.last_mut() {
                    Some(Event::Audio(audio)) => audio.extend(frame),
                    _ => output.push(Event::Audio(frame)),
                }
                if voice {
                    self.voiced += 320;
                    if self.quiet == 0 || self.voiced >= RESUME_VOICED_SAMPLES {
                        if self.quiet >= PAUSE_MS * 16 {
                            output.push(Event::Resume);
                        }
                        self.quiet = 0;
                    }
                } else {
                    self.voiced = 0;
                    self.quiet += 320;
                }
                if !voice && self.quiet == PAUSE_MS * 16 {
                    output.push(Event::Pause);
                }
                let complete = self.quiet >= (PAUSE_MS + COMMIT_GRACE_MS) * 16;
                if complete || self.speech_len >= HARD_LIMIT_MS * 16 {
                    output.push(if complete { Event::End } else { Event::Limit });
                    self.speech_len = 0;
                    self.active = false;
                    self.voiced = 0;
                    self.quiet = 0;
                }
            }
        }
        output
    }
}
pub(crate) fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples
        .iter()
        .map(|s| (f64::from(*s) / 32768.0).powi(2))
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn silence_never_segments() {
        let mut s = Segmenter::default();
        for _ in 0..1000 {
            assert!(s.push(&[0; 1600]).is_empty());
        }
        assert!(s.pre.len() <= 4800);
    }
    #[test]
    fn speech_has_preroll_and_trailing_silence() {
        let mut s = Segmenter::default();
        s.push(&[0; 4800]);
        assert!(s.push(&[3000; 16000]).is_empty());
        let out = s.push(&[0; (PAUSE_MS + COMMIT_GRACE_MS) * 16]);
        assert_eq!(out.len(), 1);
        assert!(out[0].len() <= 320000);
        assert!(!s.active);
    }
    #[test]
    fn resumed_speech_cancels_commit_without_opening_another_stream() {
        let mut s = Segmenter::default();
        let mut transitions = Vec::new();
        for (value, ms) in [(3000, 400), (0, 1280), (3000, 200), (0, 1280)] {
            transitions.extend(s.push_stream(&vec![value; ms * 16]));
        }
        transitions.retain(|e| !matches!(e, Event::Audio(_)));
        assert!(matches!(
            transitions.as_slice(),
            [Event::Start(_), Event::Pause, Event::Resume, Event::Pause]
        ));
        assert!(matches!(
            s.push_stream(&[0; 320]).as_slice(),
            [Event::Audio(_), Event::End]
        ));
        assert!(s.push_stream(&[0; 16000]).is_empty());
    }
    #[test]
    fn brief_noise_is_not_speech() {
        let mut s = Segmenter::default();
        s.push(&[10000; 1600]);
        assert!(s.push(&[0; 16000]).is_empty());
    }
    #[test]
    fn maximum_utterance_is_bounded() {
        let mut s = Segmenter::default();
        let out = s.push(&vec![3000; 400000]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 320000);
    }
    #[test]
    fn speech_over_steady_background_noise_still_endpoints() {
        let mut s = Segmenter::default();
        // Steady ambient noise (~0.024 RMS, above the 0.018 base floor).
        let bg = vec![800i16; 16000 * 3];
        let _ = s.push(&bg);
        assert!(!s.active, "steady background noise should settle as idle");
        // User speaks louder (~0.12 RMS) for 500ms, then stops back to ambient noise.
        assert!(s.push(&vec![4000i16; 8000]).is_empty());
        assert!(s.active);
        let out = s.push(&vec![800i16; (PAUSE_MS + COMMIT_GRACE_MS + 200) * 16]);
        assert_eq!(
            out.len(),
            1,
            "utterance must end when speech returns to background noise"
        );
        assert!(!s.active);
    }
    #[test]
    fn brief_noise_spike_during_trailing_silence_does_not_prevent_endpoint() {
        let mut s = Segmenter::default();
        assert!(s.push(&vec![3000i16; 6400]).is_empty());
        assert!(s.active);
        // 600ms quiet, then a 40ms click (below 60ms resume threshold), then 800ms quiet.
        let mut tail = vec![0i16; 600 * 16];
        tail.extend(vec![3000i16; 40 * 16]);
        tail.extend(vec![0i16; 800 * 16]);
        let out = s.push(&tail);
        assert_eq!(
            out.len(),
            1,
            "brief click should not reset trailing silence"
        );
        assert!(!s.active);
    }
    #[test]
    fn reset_utterance_preserves_learned_noise_floor() {
        let mut s = Segmenter::default();
        let _ = s.push(&vec![800i16; 16000 * 3]);
        assert!(!s.active);
        let floor_before = s.noise_floor;
        assert!(floor_before > 0.015);
        s.reset_utterance();
        assert_eq!(s.noise_floor, floor_before);
        assert!(s.push(&vec![800i16; 16000]).is_empty());
        assert!(
            !s.active,
            "background noise must stay idle after TTS/rotation reset"
        );
    }

    #[test]
    fn a_click_at_the_pause_boundary_does_not_signal_another_pause() {
        let mut s = Segmenter::default();
        let mut events = vec![];
        for (sample, ms) in [(4000, 400), (0, 700), (3500, 40), (0, 600)] {
            for packet in vec![sample; ms * 16].chunks(713) {
                events.extend(s.push_stream(packet));
            }
        }
        events.retain(|event| !matches!(event, Event::Audio(_)));
        assert!(matches!(
            &events[..],
            [Event::Start(_), Event::Pause, Event::End]
        ));
    }
}
