use unicode_width::UnicodeWidthStr;

/// Align columns by terminal cell width, leaving the last column unpadded.
pub(super) fn format_rows<const N: usize>(rows: &[[String; N]]) -> Vec<String> {
    let mut widths = [0; N];
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.width());
        }
    }

    rows.iter()
        .map(|row| {
            let mut line = String::new();
            for (index, cell) in row.iter().enumerate() {
                line.push_str(cell);
                if index + 1 < N {
                    let padding = widths[index].saturating_sub(cell.width());
                    line.push_str(&" ".repeat(padding + 2));
                }
            }
            line.trim_end().to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::format_rows;

    #[test]
    fn aligns_ascii_wide_halfwidth_and_combining_characters() {
        let rows = [
            ["abc", "v1", "short"].map(str::to_string),
            ["日本語", "v10", "long description"].map(str::to_string),
            ["ｶﾅ", "v2", "halfwidth"].map(str::to_string),
            ["e\u{301}", "v3", "combining"].map(str::to_string),
        ];
        assert_eq!(
            format_rows(&rows),
            vec![
                "abc     v1   short",
                "日本語  v10  long description",
                "ｶﾅ      v2   halfwidth",
                "e\u{301}       v3   combining",
            ]
        );
    }

    #[test]
    fn empty_rows_and_empty_last_cells() {
        assert!(format_rows::<3>(&[]).is_empty());
        let rows = [
            ["1", "name", ""].map(str::to_string),
            ["12", "日本語", "description"].map(str::to_string),
        ];
        assert_eq!(
            format_rows(&rows),
            vec!["1   name", "12  日本語  description"]
        );
    }
}
