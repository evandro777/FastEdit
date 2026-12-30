//! What fills the Markdown view (`ui/mdview.slint`): its blocks, their images and the code colors.

use super::*;

const MAX_IMAGE_PIXELS: u64 = 40_000_000;

/// A WebP as width, height and RGBA bytes (the first frame of an animated one).
fn decode_webp(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    // A few bytes can claim 16383x16383, over a gigabyte once decoded and copied.
    if u64::from(w) * u64::from(h) > MAX_IMAGE_PIXELS {
        return None;
    }
    let mut buf = vec![0; decoder.output_buffer_size()?];
    decoder.read_image(&mut buf).ok()?;
    if decoder.has_alpha() {
        return Some((w, h, buf));
    }
    let rgba = buf
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2], 255])
        .collect();
    Some((w, h, rgba))
}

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

/// The `Syntax` colors of code-edit-slint's editor.slint as (light, dark), by `Role`: `StyledText` takes its colors in the text, so
/// Rust needs them too (a test keeps the two in step). "" is the block's own color.
pub(super) const SYNTAX: [(&str, &str); 12] = [
    ("", ""),
    ("#57606a", "#a1a9b3"),
    ("#0550ae", "#79c0ff"),
    ("#0a3069", "#a5d6ff"),
    ("#0a3069", "#a5d6ff"),
    ("#116329", "#7ee787"),
    ("#0550ae", "#79c0ff"),
    ("#0550ae", "#569cd6"),
    ("#8250df", "#d2a8ff"),
    ("#953800", "#ffa657"),
    ("", ""),
    ("", ""),
];

/// A code block colored by its language, for the light and the dark theme, so a change of theme needs no rebuild.
fn code_text(lang: &str, code: &str) -> (slint::StyledText, slint::StyledText) {
    let tokens = highlight::code(lang, code).unwrap_or_default();
    let styled = |pick: fn((&'static str, &'static str)) -> &'static str| {
        let color = |role: Role| Some(pick(SYNTAX[role as usize])).filter(|c| !c.is_empty());
        slint::StyledText::from_markdown(&markdown::code_markup(code, &tokens, color))
            .unwrap_or_else(|_| slint::StyledText::from_plain_text(code))
    };
    (styled(|c| c.0), styled(|c| c.1))
}

/// One block of the Markdown view. `dir` is the folder of the file, where its relative images are.
fn view_block(b: markdown::Block, dir: Option<&Path>) -> ViewBlock {
    use markdown::Kind;
    let styled =
        |s: &str| slint::StyledText::from_markdown(s).unwrap_or_else(|_| slint::StyledText::from_plain_text(s));
    let (kind, level) = match b.kind {
        Kind::Text => (0, 0),
        Kind::Heading(level) => (1, level),
        Kind::Code => (2, 0),
        Kind::Rule => (3, 0),
        Kind::Image => (4, 0),
        Kind::Raw => (5, 0),
        Kind::List => (6, 0),
        Kind::Table => (7, 0),
        // A paragraph; level 1 gives it the box's color.
        Kind::Alert => (0, 1),
        Kind::PageBreak => (8, 0),
    };
    let (text, dark) = match b.kind {
        Kind::Text => (styled(&markdown::join_soft_breaks(&b.text)), styled("")),
        Kind::Alert => {
            // FastMarkdown numbers the alert kinds in Note, Tip, Important, Warning, Caution order.
            let icon = fastedit_core::preview::ALERT_ICONS
                .get(usize::from(b.alert.saturating_sub(1)))
                .copied()
                .unwrap_or_default();
            (styled(&format!("{icon} {}", b.text)), styled(""))
        }
        Kind::Code => code_text(&b.lang, &b.text),
        _ => (styled(""), styled("")),
    };
    // StyledText has no headings and no font weight, only bold: a heading with a link or code is drawn bold by it.
    let rich = matches!(b.kind, Kind::Heading(_))
        .then(|| markdown::rich_heading(&b.text))
        .flatten()
        .and_then(|source| slint::StyledText::from_markdown(&source).ok());
    // Any other heading is a plain `Text` in a bigger size, with a leading emoji split off to be drawn in the emoji
    // font. Its inline markup is dropped, and so is the one font per block of StyledText.
    let heading_text = if matches!(b.kind, Kind::Heading(_)) {
        markdown::plain(&b.text)
    } else {
        String::new()
    };
    // Split, a centered heading would leave its emoji behind at the left.
    let (lead, heading) = if b.halign == 0 {
        split_emoji(&heading_text)
    } else {
        ("", heading_text.as_str())
    };
    let is_rich = rich.is_some();
    let text = rich.unwrap_or(text);
    // No network: a remote image, or one that does not load, shows its alt text.
    let local_image = |url: &str| image_path(dir, url).and_then(|p| load_image(&p));
    let fallback = local_image(&b.url).unwrap_or_default();
    let dark_image = local_image(&b.dark_url).unwrap_or_else(|| fallback.clone());
    let image = local_image(&b.light_url).unwrap_or(fallback);
    // Each column's share of the table follows its longest cell, within limits so none is crushed.
    let columns = b.align.len();
    let widths = markdown::table_widths(&b.rows);
    let mut rows: Vec<TableRow> = b
        .rows
        .iter()
        .enumerate()
        .map(|(r, row)| TableRow {
            cells: model(
                (0..columns)
                    .map(|c| {
                        let src = row.get(c).map_or("", String::as_str);
                        let bold = r == 0 && !src.is_empty();
                        TableCell {
                            text: if bold {
                                styled(&format!("**{src}**"))
                            } else {
                                styled(src)
                            },
                            align: b.align[c] as i32,
                            width: widths[c],
                        }
                    })
                    .collect(),
            ),
            ..Default::default()
        })
        .collect();
    if b.kind == Kind::List {
        rows = markdown::list_items(&b.text)
            .into_iter()
            .map(|item| TableRow {
                cells: model(vec![TableCell {
                    text: styled(&item.text),
                    ..Default::default()
                }]),
                marker: item.marker.into(),
                level: item.level as i32,
            })
            .collect();
    }
    ViewBlock {
        kind,
        // An image's level is its asked-for width.
        level: if b.kind == Kind::Image {
            i32::from(b.width)
        } else {
            i32::from(level)
        },
        joins: b.joins,
        text,
        dark,
        rows: model(rows),
        lead: lead.into(),
        alert: i32::from(b.alert),
        rich: is_rich,
        halign: i32::from(b.halign),
        link: b.link.into(),
        // A code block's is what its Copy button takes.
        plain: if matches!(b.kind, Kind::Text | Kind::Alert | Kind::List) {
            "".into()
        } else if matches!(b.kind, Kind::Heading(_)) {
            heading.into()
        } else {
            b.text.into()
        },
        image,
        dark_image,
        icon_width: i32::from(b.width),
        icon_height: i32::from(b.height),
        depth: i32::from(b.depth),
    }
}

/// The blocks of the open text for the Markdown view; nothing when it is not showing, so it costs no memory then.
pub(super) fn refresh_view(app: &mut App, ui: &Main) {
    let blocks = match app.tabs.active() {
        Some(doc) if doc.view && doc.is_markdown() => {
            let dir = doc.path.as_deref().and_then(Path::parent);
            fastedit_core::preview::blocks(doc.editor.buf.text())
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
    fn a_webp_decodes_to_rgba_and_garbage_does_not() {
        // 3x2, opaque red, lossless (made with ImageMagick).
        let webp = [
            0x52, 0x49, 0x46, 0x46, 0x1c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c, 0x0f, 0x00,
            0x00, 0x00, 0x2f, 0x02, 0x40, 0x00, 0x00, 0x07, 0x10, 0xfd, 0x8f, 0xfe, 0x07, 0x22, 0xa2, 0xff, 0x01, 0x00,
        ];
        let (w, h, rgba) = decode_webp(&webp).unwrap();
        assert_eq!((w, h, rgba.len()), (3, 2, 3 * 2 * 4));
        assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
        assert!(decode_webp(b"not an image").is_none());
        // The same file claiming 16383x16383: read as a header, refused before the pixels are asked for.
        let mut huge = webp;
        huge[21..25].copy_from_slice(&[0xfe, 0xbf, 0xff, 0x0f]);
        let header = image_webp::WebPDecoder::new(std::io::Cursor::new(&huge[..])).unwrap();
        assert_eq!(header.dimensions(), (16383, 16383));
        assert!(decode_webp(&huge).is_none());
    }

    #[test]
    fn local_image_paths_are_percent_decoded_and_remote_ones_skipped() {
        let dir = Some(Path::new("/n"));
        assert_eq!(image_path(dir, "my%20pic.png"), Some("/n/my pic.png".into()));
        assert_eq!(image_path(dir, "https://x.org/a.png"), None);
        assert_eq!(image_path(None, "a.png"), None);
    }
}
