//! 文本显示宽度：基于 Unicode 宽度标准（UAX #11 / 组合字符零宽），
//! 供提交正文行宽检查、通用诊断标记对齐与 Markdown 表格对齐共用。

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// 按 Unicode 显示宽度计算字符串占用的终端列数。
///
/// 中日韩全角字符通常计 2 列，组合附加符号等零宽字符计 0 列，其余字符计 1 列。
pub(crate) fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// 返回首个使前缀显示宽度超过 `max_width` 的字素簇字节起点；未超限时返回 `None`。
///
/// 按扩展字素簇边界推进并调用 [`display_width`]，保证组合附加符号、变体选择符
/// （如 `❤️` 中的 `U+FE0F`）与 ZWJ emoji 序列都与所属显示字符保持一体，不会把
/// 标记起点落在字符内部。
pub(crate) fn overflow_byte_offset(line: &str, max_width: usize) -> Option<usize> {
    for (offset, grapheme) in line.grapheme_indices(true) {
        let end = offset + grapheme.len();
        if display_width(&line[..end]) > max_width {
            return Some(offset);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_ascii_and_cjk_display_width() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("中文"), 4);
        assert_eq!(display_width("ab中文"), 6);
    }

    #[test]
    fn counts_combining_marks_as_zero_width() {
        assert_eq!(display_width("e\u{0301}"), 1);
        assert_eq!(display_width(&"e\u{0301} ".repeat(25)), 50);
    }

    #[test]
    fn overflow_offset_lands_on_base_character_with_combining_marks() {
        // 36 次 "e\u{0301} " 恰好 72 列，追加的 'x' 在第 73 列越界。
        let prefix = "e\u{0301} ".repeat(36);
        let line = format!("{prefix}x");
        assert_eq!(display_width(&prefix), 72);
        assert_eq!(display_width(&line), 73);
        assert_eq!(overflow_byte_offset(&line, 72), Some(prefix.len()));
        assert_eq!(overflow_byte_offset(&prefix, 72), None);
    }

    #[test]
    fn overflow_offset_starts_at_full_emoji_grapheme_cluster() {
        // 70 列 "a " + 1 列 'a' = 71 列；❤️（U+2764 + U+FE0F）跨第 72-73 列，'x' 在第 74 列。
        let prefix = format!("{}a", "a ".repeat(35));
        let line = format!("{prefix}❤️x");
        assert_eq!(display_width(&prefix), 71);
        assert_eq!(display_width(&line), 74);
        assert_eq!(overflow_byte_offset(&line, 72), Some(prefix.len()));
        assert_eq!(&line[prefix.len()..], "❤️x");
        assert_eq!(display_width(&line[prefix.len()..]), 3);
    }
}
