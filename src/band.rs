//! Amateur band lookup. The GPA100 selects its band from the frequency it is
//! sent, so this table is used for display and sanity checks only.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Band {
    pub name: &'static str,
    pub low_hz: u64,
    pub high_hz: u64,
}

/// Bands the GPA100 covers (160 m to 6 m). Edges are the widest common
/// allocation across IARU regions; check them against your licence.
pub const BANDS: &[Band] = &[
    Band { name: "160m", low_hz: 1_800_000, high_hz: 2_000_000 },
    Band { name: "80m", low_hz: 3_500_000, high_hz: 4_000_000 },
    Band { name: "60m", low_hz: 5_250_000, high_hz: 5_450_000 },
    Band { name: "40m", low_hz: 7_000_000, high_hz: 7_300_000 },
    Band { name: "30m", low_hz: 10_100_000, high_hz: 10_150_000 },
    Band { name: "20m", low_hz: 14_000_000, high_hz: 14_350_000 },
    Band { name: "17m", low_hz: 18_068_000, high_hz: 18_168_000 },
    Band { name: "15m", low_hz: 21_000_000, high_hz: 21_450_000 },
    Band { name: "12m", low_hz: 24_890_000, high_hz: 24_990_000 },
    Band { name: "10m", low_hz: 28_000_000, high_hz: 29_700_000 },
    Band { name: "6m", low_hz: 50_000_000, high_hz: 54_000_000 },
];

pub fn band_for(hz: u64) -> Option<&'static Band> {
    BANDS.iter().find(|b| (b.low_hz..=b.high_hz).contains(&hz))
}

/// Formats Hz as `14.074.000` style MHz.
pub fn format_hz(hz: u64) -> String {
    format!("{}.{:03}.{:03}", hz / 1_000_000, (hz / 1_000) % 1_000, hz % 1_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookups() {
        assert_eq!(band_for(14_074_000).map(|b| b.name), Some("20m"));
        assert_eq!(band_for(1_840_000).map(|b| b.name), Some("160m"));
        assert_eq!(band_for(50_313_000).map(|b| b.name), Some("6m"));
        assert_eq!(band_for(11_000_000), None);
        assert_eq!(format_hz(7_074_500), "7.074.500");
    }
}
