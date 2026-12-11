//! A barn's colour: what the dashboard draws a machine in.
//!
//! Stored on the barn as `color`, a `#rrggbb` string, and synced like any other
//! barn content — set it on one machine and every machine draws that barn the
//! same. Unset, the colour is picked from the barn's name, so every machine is
//! coloured before anyone chooses.
//!
//! Input is forgiving (a swatch name, `#hex` or bare hex, any case); storage is
//! not. [`normalize`] is the one way in, so a barn file only ever holds
//! lowercase `#rrggbb` and two machines that chose "Green" and "#5FC28A" agree
//! on the content hash.

use ratatui::style::Color;

/// Named colours that read well on a dark terminal. None is close to the
/// dashboard's gold title, so a machine colour never looks like the brand.
///
/// Order is load-bearing: the auto pick indexes into this list, so reordering
/// or inserting repaints every barn that has no colour set.
pub const SWATCHES: [(&str, &str); 7] = [
    ("sky", "#4fb3e8"),
    ("coral", "#e8735a"),
    ("green", "#5fc28a"),
    ("violet", "#b48ef0"),
    ("teal", "#4fc9c0"),
    ("pink", "#ef7fb3"),
    ("orange", "#f29a3c"),
];

/// Turn what a person typed into the value to store.
///
/// - blank or `auto` → `Ok(None)`: clear it, go back to the auto pick
/// - a swatch name → that swatch's hex
/// - `#rrggbb` or `rrggbb` → lowercase `#rrggbb`
///
/// Anything else is an error naming what would have worked.
pub fn normalize(input: &str) -> Result<Option<String>, String> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() || s == "auto" {
        return Ok(None);
    }
    if let Some((_, hex)) = SWATCHES.iter().find(|(name, _)| *name == s) {
        return Ok(Some((*hex).to_string()));
    }
    let hex = s.strip_prefix('#').unwrap_or(&s);
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(Some(format!("#{}", hex)));
    }
    let names: Vec<&str> = SWATCHES.iter().map(|(n, _)| *n).collect();
    Err(format!(
        "'{}' is not a colour. Use a hex code like #5fc28a, one of {}, or 'auto'.",
        input.trim(),
        names.join(", ")
    ))
}

fn hex_to_color(hex: &str) -> Option<Color> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some(Color::Rgb(p(0)?, p(2)?, p(4)?))
}

/// The swatch a barn gets when none is set, picked from its name.
///
/// FNV-1a rather than `DefaultHasher`: std's hasher is randomly seeded per
/// process, and a machine whose colour changed every launch could not be
/// recognised by it — which is the only thing the colour is for.
///
/// Seven swatches, so two barns can share one. Setting `color` settles it.
pub fn auto(name: &str) -> Color {
    let mut h: u32 = 2166136261;
    for b in name.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(16777619);
    }
    hex_to_color(SWATCHES[h as usize % SWATCHES.len()].1).expect("swatches are valid hex")
}

/// The colour to draw a barn in: its own if set and readable, otherwise
/// [`auto`]. A malformed stored value (a hand-edited file, a peer on some
/// future format) falls back rather than drawing nothing.
pub fn resolve(name: &str, color: Option<&str>) -> Color {
    color.and_then(hex_to_color).unwrap_or_else(|| auto(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_keeps_its_auto_colour_across_runs() {
        // Pinned values, not just f(x) == f(x): a seeded hasher passes that
        // within one process and still repaints every machine on each launch.
        assert_eq!(auto("smashed-air"), Color::Rgb(95, 194, 138));
        assert_eq!(auto("camerons-imac"), Color::Rgb(180, 142, 240));
        assert_eq!(auto("camera pi"), Color::Rgb(232, 115, 90));
    }

    #[test]
    fn a_set_colour_wins_over_the_auto_pick() {
        assert_eq!(resolve("smashed-air", Some("#ff0000")), Color::Rgb(255, 0, 0));
        assert_eq!(resolve("smashed-air", None), auto("smashed-air"));
    }

    #[test]
    fn a_malformed_stored_colour_falls_back_to_auto() {
        assert_eq!(resolve("smashed-air", Some("chartreuse")), auto("smashed-air"));
        assert_eq!(resolve("smashed-air", Some("#12")), auto("smashed-air"));
    }

    #[test]
    fn every_spelling_of_one_colour_stores_the_same_value() {
        // Stored values feed the sync hash: two machines that picked the same
        // colour in different words must not look like a conflict.
        for input in ["green", "Green", " GREEN ", "#5fc28a", "#5FC28A", "5fc28a"] {
            assert_eq!(normalize(input).unwrap().as_deref(), Some("#5fc28a"), "{input:?}");
        }
    }

    #[test]
    fn blank_or_auto_clears_the_colour() {
        assert_eq!(normalize("").unwrap(), None);
        assert_eq!(normalize("  ").unwrap(), None);
        assert_eq!(normalize("Auto").unwrap(), None);
    }

    #[test]
    fn nonsense_is_refused_with_the_options() {
        let err = normalize("chartreuse").unwrap_err();
        assert!(err.contains("#5fc28a") && err.contains("violet") && err.contains("auto"), "{err}");
        assert!(normalize("#12345").is_err());
        assert!(normalize("#ggggggg").is_err());
        assert!(normalize("#gggggg").is_err());
    }

    #[test]
    fn no_swatch_is_the_dashboard_gold() {
        for (name, hex) in SWATCHES {
            assert_ne!(hex, "#d4a020", "{name}");
            assert_ne!(hex, "#b8860b", "{name}");
        }
    }
}
