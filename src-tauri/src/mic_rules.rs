//! Which microphone to record from: your pick, else the next one in your
//! order that's plugged in; and noticing a microphone that sends nothing.
//! Free of Tauri so it can be tested on any OS.

/// How many microphones the order remembers.
pub const ORDER_LEN: usize = 8;

/// The microphone to use from those plugged in (`present`, by name): your
/// pick, else the first of your order that's there. None leaves it to
/// Windows' default, as does choosing Default (`selected` None).
pub fn pick_microphone(
    selected: Option<&str>,
    order: &[String],
    present: &[&str],
) -> Option<String> {
    let selected = selected?;
    std::iter::once(selected)
        .chain(order.iter().map(String::as_str))
        .find(|name| present.contains(name))
        .map(str::to_string)
}

/// The order after you pick a microphone: it goes first, and the order
/// keeps the last `ORDER_LEN`.
pub fn ranked_first(order: &[String], name: &str) -> Vec<String> {
    std::iter::once(name.to_string())
        .chain(order.iter().filter(|n| *n != name).cloned())
        .take(ORDER_LEN)
        .collect()
}

/// How much of a recording is heard before a silent microphone is named.
const QUIET_AFTER_SAMPLES: usize = 16_000 * 5 / 2;
/// Loudest sample of a microphone that sends nothing: about -80 dBFS. A
/// working one hears the room above this; a muted one sends zeros.
const QUIET_PEAK: f32 = 1e-4;
/// Loudest sample that says the microphone is back: about -60 dBFS.
const HEARD_PEAK: f32 = 1e-3;

/// Watches the start of a dictation for a microphone that sends no sound at
/// all (muted, or switched off), so the bar can say so before you've talked
/// to nothing.
#[derive(Debug, Default)]
pub struct QuietWatch {
    heard: usize,
    peak: f32,
    quiet: bool,
    done: bool,
}

impl QuietWatch {
    /// Some(true) when the microphone has sent nothing for long enough,
    /// Some(false) when sound comes after that; None otherwise.
    pub fn feed(&mut self, samples: &[f32]) -> Option<bool> {
        if self.done {
            return None;
        }
        let peak = samples.iter().fold(0.0f32, |p, s| p.max(s.abs()));
        if self.quiet {
            if peak >= HEARD_PEAK {
                // Once it's back, the rest of the recording isn't watched.
                self.quiet = false;
                self.done = true;
                return Some(false);
            }
            return None;
        }
        self.peak = self.peak.max(peak);
        self.heard += samples.len();
        if self.peak >= QUIET_PEAK {
            self.done = true;
            return None;
        }
        if self.heard >= QUIET_AFTER_SAMPLES {
            self.quiet = true;
            return Some(true);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_microphone_that_sends_nothing_is_named_once() {
        let zeros = vec![0.0f32; 512];
        let mut w = QuietWatch::default();
        let mut said = Vec::new();
        for _ in 0..100 {
            if let Some(q) = w.feed(&zeros) {
                said.push(q);
            }
        }
        assert_eq!(said, [true]);
        // Sound comes: it's said once, and the watch ends.
        let mut loud = zeros.clone();
        loud[10] = 0.2;
        assert_eq!(w.feed(&loud), Some(false));
        assert_eq!(w.feed(&zeros), None);
    }

    #[test]
    fn a_quiet_room_is_not_a_silent_microphone() {
        // Room noise around -66 dBFS.
        let room: Vec<f32> = (0..512)
            .map(|i| if i % 2 == 0 { 5e-4 } else { -5e-4 })
            .collect();
        let mut w = QuietWatch::default();
        assert!((0..100).all(|_| w.feed(&room).is_none()));
        // Too short to tell.
        let mut w = QuietWatch::default();
        assert!((0..20).all(|_| w.feed(&[0.0; 512]).is_none()));
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn the_first_microphone_plugged_in_wins() {
        let order = names(&["Jabra Evolve2", "Yeti", "Laptop array"]);
        // The headset is there: it's used.
        assert_eq!(
            pick_microphone(
                Some("Jabra Evolve2"),
                &order,
                &["Laptop array", "Jabra Evolve2"]
            ),
            Some("Jabra Evolve2".into())
        );
        // Unplugged: the next one in the order, not Windows' default.
        assert_eq!(
            pick_microphone(Some("Jabra Evolve2"), &order, &["Laptop array", "Yeti"]),
            Some("Yeti".into())
        );
        // None of them: Windows' default.
        assert_eq!(
            pick_microphone(Some("Jabra Evolve2"), &order, &["USB Audio"]),
            None
        );
        // Default chosen: Windows' default, whatever the order.
        assert_eq!(pick_microphone(None, &order, &["Yeti"]), None);
    }

    #[test]
    fn a_picked_microphone_goes_first() {
        let order = names(&["Yeti", "Laptop array"]);
        assert_eq!(
            ranked_first(&order, "Laptop array"),
            names(&["Laptop array", "Yeti"])
        );
        assert_eq!(
            ranked_first(&order, "Jabra"),
            names(&["Jabra", "Yeti", "Laptop array"])
        );
        let long: Vec<String> = (0..10).map(|i| format!("Mic {i}")).collect();
        assert_eq!(ranked_first(&long, "New").len(), ORDER_LEN);
    }
}
