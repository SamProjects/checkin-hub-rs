// The GitHub repository ID survives the checkin-hub-rs -> sichen rename.
// Never rely on a redirect or a new repository created at the former name.
pub const RELEASES: &str = "https://api.github.com/repositories/1498644749/releases";

pub fn repository(html_url: &str, tag: &str) -> Option<&'static str> {
    ["SamProjects/sichen", "SamProjects/checkin-hub-rs"]
        .into_iter()
        .find(|name| {
            html_url.eq_ignore_ascii_case(&format!("https://github.com/{name}/releases/tag/{tag}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_release_to_either_official_name_and_exact_version() {
        for name in ["sichen", "SiChen", "checkin-hub-rs"] {
            let url = format!("https://github.com/SamProjects/{name}/releases/tag/v0.3.12");
            assert!(repository(&url, "v0.3.12").is_some());
            assert!(repository(&url, "v0.3.13").is_none());
        }
        assert!(repository(
            "https://github.com/other/sichen/releases/tag/v0.3.12",
            "v0.3.12"
        )
        .is_none());
    }
}
