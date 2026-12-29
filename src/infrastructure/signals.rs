/// The signals this process was started to ignore, as `nohup` has it ignore the terminal's end: a
/// handler would undo that, for a session's client too.
pub fn ignored(signal: i32) -> bool {
    std::fs::read_to_string("/proc/self/status").is_ok_and(|status| is_ignored(&status, signal))
}

fn is_ignored(status: &str, signal: i32) -> bool {
    status
        .lines()
        .find_map(|line| line.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask >> (signal - 1) & 1 == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signals_bit_in_the_mask_says_whether_it_is_ignored() {
        // SIGHUP, 1, and SIGPIPE, 13.
        let status = "Name:\tai-task\nSigBlk:\tffffffffffffffff\nSigIgn:\t0000000000001001\n";

        for (signal, expected) in [(1, true), (2, false), (12, false), (13, true), (15, false)] {
            assert_eq!(is_ignored(status, signal), expected, "{signal}");
        }
        assert!(!is_ignored("SigIgn:\tno mask\n", 1));
        assert!(!is_ignored("", 1));
    }
}
