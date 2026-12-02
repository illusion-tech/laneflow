//! CommonMark 围栏代码块边界识别，供 `markdown_tables` 与 `commit_checks` 共用。

/// 已打开的围栏代码块标记：字符类型（`` ` `` 或 `~`）与开围栏长度。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Fence {
    marker: char,
    length: usize,
}

/// CommonMark 围栏开头：`` ` `` 或 `~` 至少连续 3 个。
pub(crate) fn opening_fence(line: &str) -> Option<Fence> {
    let trimmed = line.trim_start();
    let marker = match trimmed.chars().next()? {
        marker @ ('`' | '~') => marker,
        _ => return None,
    };
    let length = trimmed.chars().take_while(|ch| *ch == marker).count();
    (length >= 3).then_some(Fence { marker, length })
}

/// 与开围栏同一字符、长度不短于开围栏且其后只有空白的行。
pub(crate) fn is_closing_fence(line: &str, fence: Fence) -> bool {
    let trimmed = line.trim_start();
    let marker_length = trimmed.chars().take_while(|ch| *ch == fence.marker).count();
    marker_length >= fence.length && trimmed[marker_length..].trim().is_empty()
}
