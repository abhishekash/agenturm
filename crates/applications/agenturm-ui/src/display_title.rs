//! Presentation of a saved title, never a replacement for an owner key or source text.

/// Label a filename-shaped title without making the operator read its generated
/// key. Only inspect a title already supplied for display; do not open the file,
/// infer its contents, or rewrite authored text in the ledger/editor.
pub fn human_task_title(title: &str) -> &str {
    let text = title.trim();
    if uuid(text.as_bytes())
        || matches!(text.len(), 32 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return "Unnamed task";
    }
    let name = text.rsplit(['/', '\\']).next().unwrap_or(text);
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return title;
    };
    if text.chars().any(char::is_whitespace)
        || ext.is_empty()
        || !ext.bytes().all(|b| b.is_ascii_alphanumeric())
        || !(stem.as_bytes().windows(36).any(uuid)
            || stem
                .split(|c: char| !c.is_ascii_hexdigit())
                .any(|s| s.len() >= 32))
    {
        return title;
    }
    let image = ["png", "jpg", "jpeg", "webp", "gif", "bmp", "heic"]
        .iter()
        .any(|x| ext.eq_ignore_ascii_case(x));
    if image
        && stem
            .split(['-', '_', '.'])
            .any(|s| s.eq_ignore_ascii_case("clipboard"))
    {
        "Clipboard image"
    } else if image {
        "Image file"
    } else {
        "Generated file"
    }
}

pub(crate) fn uuid(bytes: &[u8]) -> bool {
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_generated_filenames_but_preserves_ordinary_numbers_and_prose() {
        let id = "bce737f5-19c9-4eb8-88b2-364d2bb58c31";
        assert_eq!(
            human_task_title(&format!("/tmp/pi-clipboard-{id}.PNG")),
            "Clipboard image"
        );
        assert_eq!(human_task_title(id), "Unnamed task");
        assert_eq!(human_task_title(&format!("capture-{id}.jpg")), "Image file");
        assert_eq!(
            human_task_title("cache/0123456789abcdef0123456789abcdef.log"),
            "Generated file"
        );
        for title in [
            "Fix checkout 401",
            "docs/release-0.3.17.md",
            "Review 支払い",
            "Screenshot 2.png",
        ] {
            assert_eq!(human_task_title(title), title);
        }
    }
}
