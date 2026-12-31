//! Resolves local images for the shared Markdown preview.

use super::*;
use fastedit_core::render::decode_webp;

fn load_image(path: &Path) -> Option<slint::Image> {
    // A pipe or a device could block the window forever.
    if !path.is_file() {
        return None;
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("webp")) {
        let (w, h, rgba) = decode_webp(&std::fs::read(path).ok()?)?;
        let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        return Some(slint::Image::from_rgba8(pixels));
    }
    slint::Image::load_from_path(path).ok()
}

/// Where a local image of a file in `dir` is; None for a remote one.
pub(super) fn image_path(dir: Option<&Path>, url: &str) -> Option<PathBuf> {
    dir.filter(|_| !url.is_empty() && !url.starts_with("//") && !url.contains("://"))
        .map(|d| d.join(&*decoded(url)))
}

fn view_block(block: markdown::Block, dir: Option<&Path>) -> ViewBlock {
    fast_markdown_slint::view_block!(markdown, block, |url| {
        image_path(dir, url).and_then(|path| load_image(&path))
    })
}

/// The blocks of the open text for the Markdown view; nothing when it is not showing, so it costs no memory then.
pub(super) fn refresh_view(app: &mut App, ui: &Main) {
    let blocks = match app.tabs.active() {
        Some(doc) if doc.view && doc.is_markdown() => {
            let dir = doc.path.as_deref().and_then(Path::parent);
            markdown::blocks(doc.editor.buf.text())
                .into_iter()
                .map(|b| view_block(b, dir))
                .collect()
        }
        _ => Vec::new(),
    };
    ui.set_view_blocks(model(blocks));
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastedit_core::highlight::Role;
    use fastedit_core::render::SYNTAX;

    #[test]
    fn local_readme_images_follow_the_preview_theme() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let source = "# <img src=\"packaging/io.github.evandro777.FastEdit.svg\" width=\"36\" height=\"36\" alt=\"\"> FastEdit\n\n\
                      <picture>\n<source media=\"(prefers-color-scheme: dark)\" srcset=\"docs/screenshots/main-dark.png\">\n\
                      <img src=\"docs/screenshots/main-light.png\" alt=\"Screenshot\">\n</picture>\n";
        let mut blocks = markdown::blocks(source).into_iter();
        let heading = view_block(blocks.next().unwrap(), Some(&root));
        assert_eq!(heading.plain.as_str(), "FastEdit");
        assert_eq!((heading.icon_width, heading.icon_height), (36, 36));
        assert!(heading.image.size().width > 0);

        let picture = blocks.next().unwrap();
        assert_eq!(picture.dark_url, "docs/screenshots/main-dark.png");
        assert_eq!(picture.url, "docs/screenshots/main-light.png");
        let missing_dark = markdown::Block {
            dark_url: "missing.png".into(),
            ..picture.clone()
        };
        let rendered = view_block(picture, Some(&root));
        assert_ne!(rendered.image, rendered.dark_image);
        let rendered = view_block(missing_dark, Some(&root));
        assert_eq!(rendered.image, rendered.dark_image);
        assert!(blocks.next().is_none());
    }

    #[test]
    fn html_in_a_paragraph_does_not_show_it_as_source() {
        let src = "a<br>b <b>c</b> <kbd>K</kbd> <span>s</span><!-- x --> <u>u</u>\n\n| a<br>b |\n|---|\n";
        let blocks = markdown::blocks(src);
        let listy = markdown::blocks("a<br>- b\n\n| - a<br>- b |\n|---|\n");
        for text in [
            &blocks[0].text,
            &blocks[1].rows[0][0],
            &listy[0].text,
            &listy[1].rows[0][0],
        ] {
            assert!(slint::StyledText::from_markdown(text).is_ok(), "{text:?}");
        }
    }

    #[test]
    fn a_heading_with_a_link_or_code_is_one_styled_text_can_draw() {
        for src in [
            "# A [b](c.md) `d`",
            "## **x** [y](z)",
            "# <a href=\"u.md\">T</a> <b>b</b>",
        ] {
            let text = markdown::rich_heading(&markdown::blocks(src)[0].text).unwrap();
            assert!(slint::StyledText::from_markdown(&text).is_ok(), "{text:?}");
        }
        assert_eq!(markdown::rich_heading("plain *one*"), None);
    }

    #[test]
    fn the_view_code_colors_are_the_editors() {
        let slint =
            std::fs::read_to_string(std::path::Path::new(code_edit_slint::UI_DIR).join("editor.slint")).unwrap();
        for (role, (light, dark)) in SYNTAX.iter().enumerate().filter(|(_, c)| !c.0.is_empty()) {
            let line = format!("if role == {role} {{ return Kit.dark ? {dark} : {light}; }}");
            assert!(slint.contains(&line), "{line}");
        }
    }

    #[test]
    fn code_markup_is_markdown_slint_accepts() {
        let code = "<b> `x` *y* & \\\n\n\t# - 1. </font>  \"s\"";
        let tokens = vec![vec![(0..3, Role::Keyword)], Vec::new(), vec![(1..2, Role::Muted)]];
        let markup = markdown::code_markup(code, &tokens, |_| Some("#6f3fc0"));
        assert!(slint::StyledText::from_markdown(&markup).is_ok(), "{markup}");
    }

    #[test]
    fn local_image_paths_are_percent_decoded_and_remote_ones_skipped() {
        let dir = Some(Path::new("/n"));
        assert_eq!(image_path(dir, "my%20pic.png"), Some("/n/my pic.png".into()));
        assert_eq!(image_path(dir, "https://x.org/a.png"), None);
        assert_eq!(image_path(None, "a.png"), None);
    }
}
