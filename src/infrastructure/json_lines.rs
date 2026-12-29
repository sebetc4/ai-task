use serde::de::DeserializeOwned;

/// `None` for a line that is no such object, in place of serde's error, which quotes what it holds.
pub fn read<T: DeserializeOwned>(lines: &[u8]) -> Vec<Option<T>> {
    let lines = lines.strip_suffix(b"\n").unwrap_or(lines);
    if lines.is_empty() {
        return Vec::new();
    }
    lines
        .split(|byte| *byte == b'\n')
        .map(|line| {
            // serde reads an array into a struct too.
            let object = line.trim_ascii_start().starts_with(b"{");
            object.then(|| serde_json::from_slice(line).ok()).flatten()
        })
        .collect()
}
