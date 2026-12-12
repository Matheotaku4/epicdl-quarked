//! Epic playtime, in seconds, from the library service. Quark shows this value
//! on the game page; it never replaces it with local session estimates.

use crate::api::EpicApi;
use crate::error::Result;

pub async fn fetch(api: &EpicApi, app_name: &str) -> Result<u64> {
    api.playtime(app_name).await
}

/// `12h 34m`, `45m`, `30s`.
pub fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{}s", seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_readable() {
        assert_eq!(format_duration(0), "0s");
        assert_eq!(format_duration(59), "59s");
        assert_eq!(format_duration(60), "1m");
        assert_eq!(format_duration(3_600), "1h 00m");
        assert_eq!(format_duration(45_296), "12h 34m");
    }
}
