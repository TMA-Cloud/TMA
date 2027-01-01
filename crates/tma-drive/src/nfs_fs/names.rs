//! Spelling of names. "é" can be one character or an "e" and an accent. macOS programs
//! often send the second kind and take both for the same name; the server does not.

use unicode_normalization::UnicodeNormalization;

/// The name in `there` that `name` stands for, else `name` in the usual spelling with single
/// characters, for a new item.
pub(super) fn spelled_as<'a>(name: &str, there: impl Iterator<Item = &'a str> + Clone) -> String {
    if there.clone().any(|n| crate::paths::same_name(n, name)) {
        return name.to_string();
    }
    let usual = |name: &str| name.nfc().collect::<String>().to_lowercase();
    let wanted = usual(name);
    there.into_iter().find(|n| usual(n) == wanted).map_or_else(|| name.nfc().collect(), str::to_string)
}
