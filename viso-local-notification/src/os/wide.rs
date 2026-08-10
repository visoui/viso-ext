//! Text for the fixed UTF-16 fields of Win32 structures.

/// Copy `text` into `field`, truncated to leave room for the closing NUL
/// and never splitting a surrogate pair; an empty field is left alone.
pub(super) fn copy(field: &mut [u16], text: &str) {
    let Some(room) = field.len().checked_sub(1) else {
        return;
    };
    let mut end = 0;
    for c in text.chars() {
        let mut units = [0; 2];
        let units = c.encode_utf16(&mut units);
        if end + units.len() > room {
            break;
        }
        field[end..end + units.len()].copy_from_slice(units);
        end += units.len();
    }
    field[end] = 0;
}

#[cfg(test)]
mod tests {
    use super::copy;

    fn text(field: &[u16]) -> String {
        let end = field.iter().position(|&u| u == 0).unwrap();
        String::from_utf16(&field[..end]).unwrap()
    }

    #[test]
    fn short_text_fits_with_its_nul() {
        let mut field = [0xffff; 8];
        copy(&mut field, "Hello");
        assert_eq!(text(&field), "Hello");
        assert_eq!(field[5], 0);
    }

    #[test]
    fn long_text_is_cut_to_leave_the_nul() {
        let mut field = [0xffff; 4];
        copy(&mut field, "Hello");
        assert_eq!(text(&field), "Hel");
        assert_eq!(field[3], 0);
    }

    #[test]
    fn a_surrogate_pair_is_never_split() {
        let mut field = [0xffff; 4];
        // "ab" then U+1F600, two units, which would need the NUL's slot.
        copy(&mut field, "ab\u{1F600}");
        assert_eq!(text(&field), "ab");
        let mut field = [0xffff; 5];
        copy(&mut field, "ab\u{1F600}");
        assert_eq!(text(&field), "ab\u{1F600}");
    }

    #[test]
    fn an_empty_field_is_left_alone() {
        let mut field: [u16; 0] = [];
        copy(&mut field, "Hello");
    }
}
