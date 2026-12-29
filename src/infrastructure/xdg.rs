use std::ffi::OsString;
use std::path::PathBuf;

pub fn base(
    var: impl Fn(&str) -> Option<OsString>,
    name: &str,
    under_home: &str,
) -> Option<PathBuf> {
    // The XDG base directories have a relative path ignored.
    let absolute = |name| var(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    absolute(name).or_else(|| absolute("HOME").map(|home| home.join(under_home)))
}

#[cfg(test)]
pub fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| OsString::from(value))
    }
}
