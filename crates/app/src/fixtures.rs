//! Canned data for `scripts/ui-snapshot.sh` (`FASTEDIT_FIXTURES=empty|single|many`): every page can be rendered with nothing
//! open, one short text or a project with several tabs, without reading anything from the real system.

/// 0 empty, 1 single, 2 many; `None` when the variable is unset or unknown.
pub fn mode() -> Option<usize> {
    match std::env::var("FASTEDIT_FIXTURES").ok()?.as_str() {
        "empty" => Some(0),
        "single" => Some(1),
        "many" => Some(2),
        _ => None,
    }
}

/// The font picker's families, the same on every machine.
pub fn font_families() -> Vec<String> {
    ["DejaVu Sans Mono", "Fira Code", "JetBrains Mono", "Liberation Mono"]
        .map(String::from)
        .to_vec()
}

/// A Markdown note that exercises the wrap: a long paragraph, a URL, an unbreakable word, trailing spaces, a tab,
/// accents and the sequences a ligature font would merge.
const NOTE: &str = "# Wrap check\n\n\
The quick brown fox jumps over the lazy dog, and then keeps running through a paragraph that is long enough to wrap onto several visual rows at any window width.\n\n\
- [a link](https://example.com/a/very/long/path/that/has/no/spaces/at/all/but/does/have/slashes?query=1&other=2)\n\
- Pneumonoultramicroscopicsilicovolcanoconiosis-and-then-some-more-letters-without-any-break-opportunity\n\n\
trailing spaces   \n\
\tindented with a tab\n\
Accents: ação, coração, ünïcödé, naïve café.\n\
A [missing file](nowhere.md) and https://example.com in a sentence.\n\
Ligatures: -> => != == <= >= ::  /* */ //\n\
Emoji: 🏷️ 📥 📤 🧩 🔍 ✅\n";

const README: &str = concat!(
    "# Garden notes\n\n\
A small project for the plants on the balcony: what grows, what needs water, and when to repot.\n\n\
## 🧩 Contents\n\n\
- [Watering](docs/watering.md) and the calendar\n\
- [Soil](docs/soil.md): mixes, pH, and what to avoid\n\n\
- Seeds saved for next spring\n\n\
> Water in the morning. Leaves that stay wet overnight invite trouble.\n\n\
```sh\n\
make calendar > watering.md\n\
```\n\n\
---\n\n\
### 📥 Plants\n\n\
Tags: 🏷️ water, 📤 repot, ✅ done.\n\n\
| **Plant** | Where it lives | Days between waterings |\n|---|:-:|--:|\n| **Basil** | the sunny end of the balcony, away from the wind | 2 |\n| Aloe | `indoors` | 14 |\n\n\
Some **bold**, *italic*, ~~struck~~ and `inline code`, then a [web link](https://example.com), a [missing note](gone.md) and a long sentence that has to wrap across more than one row of the window.\n\n\
1. First step\n2. Second step\n\n\
![The app icon](",
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/io.github.evandro777.FastEdit.png)\n\n\
![A remote picture](https://example.com/none.png)\n"
);

// A raw string: a `\` continuation would eat the indentation.
const RUST: &str = r#"use std::collections::HashMap;

/// Days between waterings, by plant.
fn schedule() -> HashMap<&'static str, u32> {
    let mut days = HashMap::new();
    days.insert("basil", 2); // thirsty
    days.insert("aloe", 14);
    days
}

fn main() {
    for (plant, every) in schedule() {
        println!("{plant}: every {every} days");
    }
}
"#;

const TODO: &str = "Buy a bigger pot for the basil\nCheck the aloe\nOrder seeds\n";

/// 5 000 lines of prose (FASTEDIT_LINES to change it), some long enough to wrap, for the typing benchmark.
pub fn long_text() -> String {
    let lines = std::env::var("FASTEDIT_LINES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    (0..lines)
        .map(|i| match i % 5 {
            0 => format!("## Section {i}"),
            1 => String::new(),
            2 => "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco.".to_string(),
            3 => format!("- item {i} with `code` and a [link](https://example.com/{i})"),
            _ => "short".to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A text open in a tab: its name, its content and whether it has unsaved changes.
pub struct Tab {
    pub name: &'static str,
    pub text: String,
    pub dirty: bool,
}

pub struct Demo {
    pub tabs: Vec<Tab>,
    pub active: usize,
    /// The tab to pin (it moves to the front).
    pub pinned: Option<usize>,
    /// The files of the project folder, when there is one.
    pub project: Option<Vec<String>>,
}

fn tab(name: &'static str, text: &str, dirty: bool) -> Tab {
    Tab {
        name,
        text: text.to_string(),
        dirty,
    }
}

pub fn demo(mode: usize) -> Demo {
    match mode {
        0 => Demo {
            tabs: vec![],
            active: 0,
            pinned: None,
            project: None,
        },
        1 => Demo {
            tabs: vec![tab("note.md", NOTE, false)],
            active: 0,
            pinned: None,
            project: None,
        },
        _ => Demo {
            tabs: vec![
                tab("README.md", README, false),
                Tab {
                    name: "plan.md",
                    text: long_text(),
                    dirty: true,
                },
                tab("src/main.rs", RUST, false),
                tab("todo.txt", TODO, false),
                // Same name as the first tab: both show their folder.
                tab("seeds/README.md", TODO, false),
            ],
            // The typing benchmark types into the long text.
            active: usize::from(std::env::var_os("FASTEDIT_BENCH").is_some()),
            // README.md: first already, so the order does not change.
            pinned: Some(0),
            project: Some(
                [
                    "README.md",
                    "plan.md",
                    "todo.txt",
                    "docs/soil.md",
                    "docs/watering.md",
                    "docs/img/notes.md",
                    "src/main.rs",
                    "src/schedule.rs",
                    "seeds/basil.md",
                    "seeds/aloe.md",
                    "seeds/README.md",
                ]
                .map(String::from)
                .to_vec(),
            ),
        },
    }
}
