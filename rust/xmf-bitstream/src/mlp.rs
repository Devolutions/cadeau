//! MLP and TrueHD.

use crate::Sound;

/// Returns what each packet has, which only depends on the number of samples per second.
#[must_use]
pub fn sound(sample_rate: u32) -> Option<Sound> {
    const SAMPLES: u32 = 40;

    let factor = [1, 2, 4]
        .into_iter()
        .find(|factor| sample_rate == 44_100 * factor || sample_rate == 48_000 * factor)?;
    let samples = SAMPLES * factor;
    Some(Sound { sample_rate, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_have_the_same_duration_at_higher_rates() {
        assert_eq!(sound(48_000).expect("the rate is valid").samples, 40);
        assert_eq!(sound(192_000).expect("the rate is valid").samples, 160);
        assert_eq!(
            sound(192_000).expect("the rate is valid").duration_ns(),
            sound(48_000).expect("the rate is valid").duration_ns()
        );
        assert_eq!(sound(88_200).expect("the rate is valid").samples, 80);
        assert_eq!(sound(3 * 48_000), None);
        assert_eq!(sound(0), None);
        assert_eq!(sound(22_050), None);
    }
}
