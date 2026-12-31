# <img src="packaging/io.github.evandro777.FastEdit.svg" width="36" height="36" alt=""> FastEdit

[![CI](https://github.com/evandro777/FastEdit/actions/workflows/ci.yml/badge.svg)](https://github.com/evandro777/FastEdit/actions/workflows/ci.yml)
[![Flatpak](https://github.com/evandro777/FastEdit/actions/workflows/flatpak.yml/badge.svg)](https://github.com/evandro777/FastEdit/actions/workflows/flatpak.yml)
[![AppImage](https://github.com/evandro777/FastEdit/actions/workflows/appimage.yml/badge.svg)](https://github.com/evandro777/FastEdit/actions/workflows/appimage.yml)
[![VirusTotal](https://github.com/evandro777/FastEdit/actions/workflows/virustotal.yml/badge.svg)](https://github.com/evandro777/FastEdit/actions/workflows/virustotal.yml)
[![Release](https://img.shields.io/github/v/release/evandro777/FastEdit)](https://github.com/evandro777/FastEdit/releases/latest)
[![made-for-linux](https://img.shields.io/badge/Linux-1f425f?logo=linux)](https://www.linux.org/)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-orange)](https://opensource.org/licenses/GPL-3.0)

A light and fast Linux editor for Markdown notes and source code, built with Rust + [Slint](https://slint.dev) (software renderer, no GL). It opens in a blink, stays small (about 45 MB of memory), and keeps typing instant in files of a hundred thousand lines.

Page: <https://evandro777.github.io/FastEdit/>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
  <img src="docs/screenshots/main-light.png" alt="FastEdit with a project open: the file tree on the left, tabs on top, and a Markdown note with its marks dimmed and its headings and links colored">
</picture>

## Features

- **Syntax highlighting** for Markdown and many programming languages. In Markdown the marks (`#`, `*`, backticks, brackets) are dimmed so the words stand out, and headings, links, code and quotes are colored.
- **Projects**: open a folder or file by dragging it onto the window. A folder opens as a project; a file opens in a tab. Drag and drop is supported on X11. Open a folder and it shows as a file tree (shown on every opening, even if you hid it before). Press Ctrl+E and type a few letters of a file or folder name to open it (matches in the file name come first, then files found by their folders; the letters that matched in a file name are marked). One window per folder: opening the same folder again brings that window forward, and a file inside it opens there as a tab. Hidden files and folders are listed. Left out are binary files, `.git`, `.hg`, `.svn`, what `.gitignore` files list (**Hide files listed in .gitignore** in Preferences > Files, on by default) and the patterns in **Hidden from the project** there (`.gitignore` syntax; to start with, build output, caches and downloaded packages such as `node_modules/` or `target/`). Those patterns win over `.gitignore`: add `!.env` to see a `.env` it hides. As in git, a `!` cannot reach inside a folder that is left out as a whole (show the folder first, `!folder/`). Right-click a row to open it in the file manager (a file is selected in its folder), copy its full or relative path, rename it, or move it to the Trash. The same menu makes a new file or folder (in the clicked folder, or beside the clicked file); the **+** button above the tree (or a right click on the folder's name) makes one at the top, and the magnifier beside it is Ctrl+E (both show while the pointer is on the folder's name row; the name's tooltip is the full path). Open tabs follow a rename; tabs with unsaved changes stay open when their file is trashed.
- **Tabs** with an unsaved dot (it turns into the close button under the pointer), and a question before unsaved work is lost. A file that changed on disk is never overwritten without saying so (save again to replace that version; a newer change is warned about again), and a read-only file is not replaced. Saving keeps permissions, symlinks and line endings (when a file mixes them, the one most lines have; an `.editorconfig` can set another, see below). A hard-linked file, one with another owner or group, one with an ACL or extended attributes of your own (`user.*`, such as tags), or one in a folder you cannot add files to is written in place (a crash during that write can leave it incomplete; if the write reports an error, the message says where a whole copy of your text was kept, except in a folder you cannot add files to). A file in Windows-1252 (or Latin-1), or in UTF-16 with a byte order mark, is edited and saved back in its own encoding; a save is refused when the text has a character Windows-1252 lacks. The bar under the tabs offers to convert such a file to UTF-8 (not for `.reg`, `.bat`, `.cmd` and `.inf` files, which Windows reads the old way); the file changes only on the next save. A binary file (one with NUL characters) or broken UTF-16 opens read-only with a warning: it cannot be edited or saved. A file with lone carriage returns (old Mac line breaks) opens with a warning: saving turns them into the file's normal line breaks. A file that mixes LF and CRLF says so too. A project folder lists at most 100,000 files, and says so when it is cut.
- **Crash recovery**: while a tab has unsaved changes, a private copy of its text is written every 3 seconds to `recovery/` beside the settings. If FastEdit crashes or is killed, the next start puts each text back into its file's own tab, marked as unsaved, with a notice and a red **Reload and lose changes** button that brings the file's text back (Ctrl+Z does too). Nothing is written until you save. If the file changed since the text was typed, the notice and the first Ctrl+S say so, as for any change on disk. A file that is gone, too big or read-only, or a second unsaved text of the same file, comes back as a new, untitled tab instead, which says where it came from; **Save As** writes the file's line endings, byte order mark and encoding again, and keeps its `.editorconfig` rules. A file named on the command line stays on screen, with any untitled recovered tabs beside it. Closing the window normally removes the copies.
- **External changes**: FastEdit watches open files. A tab without unsaved edits reloads and tries to keep your place; Ctrl+Z brings the earlier text back. Turn off **Automatically reload changed files** in Preferences to reload from the notice instead. Tabs with unsaved edits keep your text and warn when the file changes on disk.
- **Many tabs**: when they do not fit, the mouse wheel over the tab row scrolls it, and the arrow button at its end lists every open file. Drag a tab to move it (pinned tabs stay in front of the others).
- **Pinned tabs**: right-click a tab to pin it, or use View → Pin tab. It moves to the front, shows a pin instead of the close button, and Ctrl+W or a middle click leave it open. The same menu has Close other tabs and Close tabs to the right (pinned and unsaved tabs stay open), Open in file manager (the file is selected in its folder), Copy path and Copy relative path (for a file inside the project folder). A project window reopens its files, pins included, the next time the folder is opened (Preferences turns that off; untitled texts and windows without a folder are not remembered). A file that is missing when the folder opens (another git branch, a drive not plugged in) stays on the list and opens again the next time the folder is opened with the file there.
- **Links in the text**: the link under the pointer is underlined. Ctrl+click a web address to open it in the browser; in Markdown, Ctrl+click a link to a file to open it as a tab, or a link to a folder to open it as a project. A Markdown link to a file that is not there is underlined in red.
- **Completing link targets**: in a saved Markdown file, typing `[text](` or `![alt](` lists the folders and files next to it (Up and Down to move, Enter, Tab or a click to pick, Esc to close). A folder opens its own list and `../` goes up to the parent; a Markdown file then offers "No heading" or one of its headings, added as `#anchor` (Ctrl+click opens the file but does not jump to the heading yet). Spaces and brackets in names are written percent-encoded.
- **Spell check** (off by default, Preferences > Spelling): marks words that none of the chosen Hunspell dictionaries has (several languages at once). In Markdown, code and front matter are left out; in source files only comments and strings are checked, with `camelCase`, `snake_case` and `kebab-case` split into words; other text is checked whole (HTML, TeX and reStructuredText count as source files, so their body text is not checked). Words under 4 letters, web addresses, emails and paths are skipped. the **Spelling** button in the status bar (it stays when spell check is off, to switch it on again; its menu lists the dictionaries in use and opens Preferences to change them), or **View > Check spelling in this file** (also in the command palette), turns it off for that tab until it is closed, nothing is saved; the right-click menu of a marked word has **Don't check this file** too. Right-click a marked word for suggestions, **Add to my dictionary** (`words.txt` beside the settings) or **Add to project words** (`.fastedit-words` in the project folder, one word a line, to commit with it). Dictionaries are the system's (`/usr/share/hunspell`; install one with, for example, `sudo apt install hunspell-pt-br`) or your own in `~/.local/share/hunspell`; only UTF-8 and Latin-1 ones are listed. A built-in list of about 3,700 tech product and tool names (`mysql`, `nginx`, `rabbitmq`...; from cspell's software-terms, MIT) is accepted too, on by default and switchable in the same list. A big dictionary adds about 25 MB of memory while on.
- **Writing in Markdown**: Enter continues a list, a numbered list, a task list or a quote, and Enter on an empty item ends it. A list numbered all "1." keeps repeating "1.". Pasting a web address over selected text turns it into a link, `[text](address)`. In any file, typing a quote, a backtick or an opening bracket adds the closing one with the caret between them (not before a word, and not for the apostrophe in "don't"); typing the closing one steps over it, and Backspace removes an empty pair. In JSON and XML, Enter after an opening bracket or tag indents one more and puts what closes it on its own line. Ctrl+Insert copies and Shift+Insert pastes. Over selected text they go around the text. Three backticks make a code block, with the caret ready for the language name. Tab indents (and Shift+Tab takes it back), also over several selected lines; on a list item it indents the whole item, wherever the caret is on it. It inserts spaces or real tabs as **Indent with** in Preferences says (spaces by default), but a Makefile or a Go file gets real tabs, and a file with indented lines keeps what its first one uses (`.editorconfig` wins over all of these).
- **EditorConfig**: `.editorconfig` files (from the file's folder up to the one with `root = true`) set `indent_style`, `indent_size`, `tab_width` (these two win over the Tab width of Preferences), `end_of_line` (`lf` or `crlf`), `trim_trailing_whitespace` and `insert_final_newline`. The last three are applied on save, and the text on screen changes with the file (Ctrl+Z takes the trimming back). `charset` and `max_line_length` are not read, and `insert_final_newline = false` removes nothing. **Use .editorconfig** (Preferences > Files, on by default) turns all of this off.
- **File type**: the colors and typing rules follow the file's name, and a new text is Markdown. Click the type in the status bar (or View → File type…) to set another for this tab; the list opens on the current one, marked "Current". It is not remembered: Save As and reopening go by the name again.
- **Markdown preview** supports local WebP images, underlined text with `<u>` or `<ins>`, and callouts with icons and custom titles. Put the title after the callout marker on the same line. The status bar shows the word count and estimated reading time.
- **Lint messages**: point at an underline to read what it means (it also shows in the status bar while the caret is on that line).
- **Markdown lint**: Markdown texts are checked against [markdownlint](https://github.com/DavidAnson/markdownlint)'s rules MD001, 003–005, 007, 009, 011, 014, 018–027, 029–032, 034, 035, 037–042, 045–051, 055, 056 and 058. Links to files that are not there count too. Problems are underlined, the status bar counts them (click for the list, grouped by rule, or by word for spelling, with each line under its group) and names the one on the caret's line. Saving a `.md` file fixes what can be fixed without guessing, as one step you can undo (and the next save makes the fixes again); Ctrl+Shift+I does it without saving. In Preferences > Languages, under Markdown, **Check while typing** turns the marks and the count off, and **Format on save** the fixes on save (both on by default; Ctrl+Shift+I still works). Texts over 1 MB are not checked. The rule options are fixed (a `.markdownlint.yaml` is not read): list indent is the indent size, two or more trailing spaces before more text stay as a line break, written as two (unless `.editorconfig` trims them), and `-`, `*`, emphasis and fence styles follow the first one in the file. MD001, 014, 018, 024, 025, 026, 037, 038, 040, 041, 042, 045, 046, 051, 055 and 056 are only reported, and so are MD020 for a line like `#Title#` (it is not a heading yet) and MD011 for an address without `://` (it may be code). In a note where changing a marker would join two lists, list markers are left as they are; likewise heading styles, where rewriting one heading would change what it says (a line break inside it).
- **Change case** (Edit menu and right-click): Uppercase, Lowercase, Title case, Sentence case (capitalizes the first letter of each line and after `.`, `!` or `?`, leaving the rest as is) and Toggle case, on the selection or the word at the caret.
- **JSON, XML, TOML and YAML syntax check**: while you type, the parser's first error is underlined, shown in the status bar on its line and counted there (click the count, or Ctrl+Shift+E). **Check while typing** under each format (Preferences > Languages, on by default) turns it off. TOML and YAML are known by their `.toml`, `.yaml` and `.yml` names. JSON comments are not errors, trailing commas are, and so is a key used twice in one object (it still formats). A key used twice is also an error in TOML, but not in YAML. XML with a DTD and texts over 1 MiB are not checked. There is no schema validation.
- **Auto format JSON and XML**: **Format on save** under JSON or XML (Preferences > Languages, off by default) runs Format document on every save of such a file, going by the name saved. It indents as Tab does (Preferences or `.editorconfig`), not as the file was indented. A file that cannot be formatted is saved as it is.
- **Format document** (Ctrl+Shift+I, the Edit menu or Ctrl+Shift+P; in Markdown, Ctrl+Shift+I is Format Markdown): re-indents a JSON or XML file as Tab would, as one step you can undo. Strings, numbers and comments are kept as written; blank lines in JSON are removed, and a comment after a value may move to its own line. A file that does not parse is left alone, with the parser's message (JSON nested more than 127 deep counts as that). XML with a DTD, CDATA, text mixed with elements or `xml:space="preserve"` is not rewritten. Files over 4 MiB are not formatted.
- Text starts at the left and wraps at the edge of the window; in Markdown, a wrapped list item or quote continues under its own text. A right-click (or the Menu key) offers Cut, Copy, Paste, Select all and Sort lines (the selected lines, ignoring case). In Markdown, its Markdown submenu has the entries of the menu bar's Markdown menu, in the same order (plus Export as HTML; Problems is only in the bar). It makes bold and italic, formats the text (the same fixes a save makes, without saving; Ctrl+Shift+I), compacts or aligns the table under the caret or the selection, and turns selected CSV or TSV lines into a table (the first line is the header; tabs win over commas; not `;`). The same submenu also makes a link (of the selection or the word at the caret; the caret waits where the address goes), and a code block, an alert (Note, Important, Warning or Tip) or a numbered or bulleted list of the selected lines or the caret's line. The bracket beside the caret and its partner are outlined, in any file (brackets in strings and comments count too; a partner very far away is not looked for).
- **Word wrap** on by default (View menu or Preferences turns it off), optional **line numbers** (off by default), a text size setting, a choice of monospace font with **ligatures** (`->`, `!=`) on by default, a scroll thumb you can drag in long files, light and dark mode that follow the system, English and Português.
- **Show whitespace** (Preferences > Whitespace, all off by default): faint marks for leading whitespace, whitespace inside the text, trailing whitespace (`·` a space, `→` a tab) and line breaks (`¶`), each with its own switch.
- Opens one file or many from the command line, or a folder: `fastedit notes.md`, `fastedit ~/notes`. Each extra folder gets its own window. A file that does not exist yet opens empty and is created by the first save.
- **Menu bar** with File, Edit, Find, Markdown, View and Help, each action beside its shortcut. Ctrl+Shift+M (or View, or Preferences) hides it; the shortcuts keep working. While it is hidden, a gear button at the top opens Preferences. Alt puts the keyboard in the bar (and shows a hidden one while you use it): arrows move, Enter opens and picks, Esc steps back.
- **Tab width** (Preferences, four by default): how wide a tab shows and how many spaces Tab inserts, unless an `.editorconfig` says otherwise.
- **Recent files and folders**: the screen with nothing open lists the last five of each; the × on a row (or Delete) takes it off the list. Turning **Show recent files and folders** off in Preferences also deletes the list. (That screen shows once the last tab is closed: a start with no file or folder opens an empty file.)
- **Starting with no folder** can reuse an open window without a folder. Starting with no arguments adds a blank tab to an eligible window, or opens a window if there is none. FastEdit looks for an already-open file across workspaces and selects its tab. On X11 or XWayland, reuse for new files and blank tabs prefers the current workspace. On native Wayland, FastEdit passes the launcher's activation token to the selected window when available. The compositor decides whether to bring that window forward.
- **Limit width** (Preferences > Languages, under Markdown, on by default) stops the Markdown view and the exported HTML page at about the number of characters in **Width** (80 by default, 20 to 400).
- **Limit width while editing** (off by default) wraps a Markdown file at the same **Width** while you write and centers it; it needs word wrap.
- The **status bar** shows what Tab inserts in the open file (**Spaces: 4** or **Tab size: 4**); click it to pick spaces or tabs and a width of 2, 4 or 8, for that tab only (not remembered, and converting no existing text). The menu marks the default and where it comes from (**(.editorconfig)**, **(preference)**, or **(default)** for LF and for an indent the file itself uses that is not your Preference); a button says **(manual)** only while you have picked something else, and picking the default takes that back. It also shows the file's encoding and line ending; click either to change how the next save writes it (UTF-8 with or without BOM, or convert to UTF-8; LF or CRLF; one that is not the default wins over an `.editorconfig` `end_of_line` for that tab). Hovering a tab shows the file's full path. With text selected it also counts the selected words.

### Keys

| Key | Does |
| --- | --- |
| Ctrl+E | Find a file in the project (or among the open files). In this list and the other search lists, the arrows move by one row and Page Up/Page Down by a list's height |
| Ctrl+Shift+P | Command palette: the Ctrl+E box with `>` typed, listing the menu bar's commands that can run now ("Edit: Uppercase") with their shortcuts. Typing `>` first in Ctrl+E does the same, and deleting it goes back to the files. Enter runs the command. The last 5 picked here (not from the menus or by shortcut) are listed first, under **Recently used**, until something is typed, also after a restart; turning off **Show recent files and folders** clears them with the other recent lists. Not listed: what is only in a right-click menu of the tabs or the file tree, or in the status bar |
| Ctrl+Shift+F | Find text in all the files of the project (or the open ones): results are grouped by file, each one a line (listed once, at its first match) with its number, Enter opens the file with the match selected. Needs at least 2 characters (a single one cannot be searched); while "Searching…" shows, the rows are the previous search's and Enter waits. Enter with nothing to open leaves the box open (in the other search lists too). Ignores case and accents (Latin letters), so "acao" finds "AÇÃO"; open files are searched with their unsaved changes; stops at 500 results; no replace, regex or whole words |
| Ctrl+F | Find text in the open file. A selection on one line fills the box, otherwise it has the last search (Ctrl+H too); typing selects the next match, Enter goes to the next, Shift+Enter to the previous (or the arrow buttons), Esc closes; the bar shows which match of how many; the other matches in view are tinted. Ignores case (accented letters too, but "a" does not find "á") unless "Aa" (Alt+C) is on; "Word" (Alt+W) finds whole words only; both also apply to replace; from the Markdown view it goes back to the text first |
| Ctrl+Shift+H | Go to a heading of the Markdown text or view (also Find > Go to heading…) |
| Ctrl+H | Find and replace: the same bar with a "Replace with" row (the chevron at the left of the bar shows or hides it). Enter there (or Replace) replaces the selected match and goes to the next; Replace all (or Ctrl+Enter there) is one undo step; Tab goes between the two boxes; Esc closes the bar, then Ctrl+Z undoes in the text |
| Ctrl+O, Ctrl+Shift+O | Open a file, open a folder |
| Ctrl+N, Ctrl+W | New file, close the tab |
| Ctrl+S, Ctrl+Shift+S | Save, save as |
| Ctrl+Tab, Ctrl+Shift+Tab | Cycle through recently used tabs. Release Ctrl to switch, click a row to open that tab, or press Esc to cancel. |
| Ctrl+Shift+R | Start and stop recording a macro: typing, keys, shortcuts, paste and the right-click actions. Not recorded: mouse clicks, the find bar, picks from the link completion. One macro per window, not saved |
| Ctrl+Shift+L | Play the macro: a window asks how many times (1 to start with, Enter plays), or "Play to end of file" runs it from the caret down (it stops as soon as a run does not move down or remove a line). While recording and playing, Home, End, Up and Down go by lines even with word wrap; one Undo takes a whole play back. A paste inside it uses what the macro itself copied or cut, else the text pasted while recording; the system clipboard is left alone |
| File ▸ Export as HTML… | In a Markdown file only (also right-click ▸ Markdown in the text). Saves one HTML page with colored code, callout icons and custom callout titles. The page follows the reader's light or dark theme. Common HTML such as `<br>`, `<details>`, `<img>` or a page-break `<div>` is kept. Scripts and unknown tags are shown as text. **Include images** embeds local images. **Keep image links** (Enter) keeps their relative paths, so save the page next to the file. To get a PDF, open the page in a browser and print to PDF. |
| Ctrl+M | Show a Markdown text rendered (headings, lists, tables, quotes, code, links, images next to the file) and back to the text; also the Edit / Preview switch at the right of the tab row. Links open in the browser, or as a tab when they point to a file |
| File ▸ Document statistics… | Lines, words, characters (with and without spaces), paragraphs, bytes and reading time, for the document and the selection. Counted when the window opens |
| Ctrl+Shift+E | List the Markdown problems (also View > Problems…, or the count in the status bar) |
| Ctrl+Shift+I | Fix the Markdown lint problems that can be fixed (Edit > Format Markdown) |
| Ctrl+plus, Ctrl+minus, Ctrl+0 | Bigger text, smaller text, the default size (Ctrl+wheel over the text zooms too) |
| Alt by itself | Use the menu bar with the arrows, shown or hidden |
| Alt + underlined letter | Open that menu. Hold Alt to see the letters, even when the menu bar is hidden |
| Ctrl+Shift+M | Show or hide the menu bar |
| Ctrl+, | Preferences. In it, Tab walks the controls, Ctrl+Tab and Ctrl+Shift+Tab turn the page |
| Ctrl+Q | Quit (asks first when something is unsaved) |
| Ctrl+Shift+B | Show or hide the file tree (also the button at the left of the tab row). Drag the line beside it to resize it |
| Ctrl+Shift+G | Git changes (needs `git` installed): changed and staged files, stage/unstage (Space), discard (Delete, asks first), commit, and a file's diff (Enter, opens the file with its old version (the index, or HEAD for staged changes) beside it, see Compare). Staging and committing act on the saved file, not on unsaved text. The tree marks files with M, A, D, U (not in git yet) or ! (conflict) |
| Compare | Right-click a file in the tree or a tab: *Select for compare*, then *Compare with selected* on another: the first is shown at the left as it was, the second is the real file at the right, edited and saved as any tab. File > *Compare with…* shows a file you pick at the left of the open tab. Each change has a → that takes the left lines into the right text (one undo step); Ctrl+Shift+D (or the ×) hides and shows the left side. The left side is a read-only editor (colours, selection, Ctrl+C); both sides scroll together, and F6 moves the keyboard between them. A staged change has no file to edit, so it has no arrows |
| Ctrl+Shift+T | Reopen the tab closed last, then the one before it (also File > Reopen closed tab). Not untitled texts or files that are gone; changes you chose not to save do not come back; forgotten on quit |
| Alt+1 | Put the keyboard in the file tree: Up, Down, Home and End move, Right and Left open and close folders (Left on a file goes to its folder), Enter opens, the Menu key or Shift+F10 shows the row's menu, Esc returns to the text |
| Ctrl+G | Go to a line (also Find > Go to line…, or "Ln, Col" in the status bar) |
| Ctrl+B, Ctrl+I | In Markdown: bold, italic on the selection (again takes it off); with nothing selected, on the word at the caret, or an empty pair to type into; just before the closing marks it steps past them. `*` marks only, one line at a time |
| Ctrl+Z, Ctrl+Shift+Z or Ctrl+Y | Undo, redo. The oldest steps are forgotten past 5,000 steps or 100 MB of changed text |
| Ctrl+A, Ctrl+C, Ctrl+X, Ctrl+V | Select all, copy, cut, paste (copy and cut with nothing selected take the whole line) |
| Ctrl+Left, Ctrl+Right, Ctrl+Backspace, Ctrl+Delete | By word |
| Double click, triple click | Select a word, a line |
| Ctrl+click | Follow a link in the text |
| Alt+Up, Alt+Down | Move the line, or the selected lines, up or down |
| Ctrl+/ | Comment the line or the selected lines, or take the comment off, in the language of the file: `//`, `#`, `--`, `%`, `;`, `::`, `<!-- -->`, `/* */` or `(* *)`. Nothing happens in plain text or a language without a grammar here (TOML, TypeScript) |
| Alt+Shift+Up, Alt+Shift+Down, Alt+click | More carets: on the line above or below, or where you click (click one again to remove it). Typing, paste, Enter, Tab, Backspace, Delete, arrows, Home and End act on all of them, and one Undo takes back what a key did at all of them. Esc, a plain click or a Ctrl shortcut other than paste (Undo included) goes back to one caret. They select nothing. Some desktops take Alt+click to move windows |

## Limitations

### Files

- Pasting several megabytes at once takes seconds and a lot of memory.
- A file over the size set in Preferences (10 MB by default, up to 1024; typing gets slow in very big files) is not opened whole: FastEdit offers its last part of that size, read-only. Such a tab is not reopened with the folder. The search in all files skips files over 20 MB. Anything that is not a regular file (a pipe, a device) is not opened.
- A binary file or broken UTF-16 cannot be edited or saved, not even under another name. UTF-16 without a byte order mark counts as binary.
- Any other file that is not UTF-8 is taken to be Windows-1252: other encodings look garbled but can be edited, so convert them to UTF-8 first, for example with `iconv`. A file that is only partly UTF-8 is not offered the conversion, which would garble the rest. UTF-8 is the only encoding FastEdit converts to, and undo does not undo a conversion.
- The read-only warning can be closed, and then nothing else says why typing does nothing.
- A write-protected file can be edited, but not saved over (save it under another name).
- A file with lone carriage returns can be edited, but saving changes those line breaks.
- Files and folders whose names are not valid UTF-8 are not listed in the project or in link completion.
- A folder opened as a project lists at most 100,000 files. The rest are not in the tree, Ctrl+E or the search in all files; a notice says so when the folder opens.
- Of git's ignore files only the `.gitignore`s inside the opened folder are read: not one above it, `.git/info/exclude` or the global one. Other windows already open take a change of these preferences the next time they start.
- Files that other programs add, remove or rename in the project show in the tree, Ctrl+E and the search in all files when the window gets the focus again, or when Ctrl+E or Ctrl+Shift+F opens.
- A change another program makes to an open file shows after about a second. A file that keeps growing (a log) is reloaded at most once a second, and not while it changes faster than it can be read.

### Not there yet

- Split panes.
- A preview of the text being composed by an input method (the committed text works).

### Display and highlighting

- Wide characters (CJK, most emoji) and combining marks count as one column, so the caret and wrapping drift on lines that have them.
- On a wrapped row, End stops before the space where the row wraps.
- Lines over 10 000 bytes (minified code) are not colored, so typing in them stays quick.
- In Markdown, fenced code is colored by its language. Languages without a bundled grammar (TOML, TypeScript, ...) stay one color, and so do fences inside quotes in the editor (the Markdown view colors them).
- In Markdown, a heading directly after a paragraph line is not colored as a heading.
- After a long jump in a big file, a code fence or comment opened far above can be colored wrongly.
- The Markdown view and the exported page understand task lists, `> [!NOTE]` boxes, footnotes and simple HTML (`<a href>` links too). Tables and `pre` written in HTML show as source in both. A page-break `<div>` shows as a dashed line, and `[x](#section)` links and footnote numbers jump in both. The view also centers what `align="center"` says, and opens a linked image on a click or Enter. Both have a Copy button on each code block (the page's needs JavaScript, and a local file or HTTPS). The view does not load images from the web. A very big document takes much more memory there.

## Install

### Flatpak

#### Install from file (no updates)

A `.flatpak` file downloaded from Releases is a one-off install (will not auto update). To get automatic updates, go to [Install with automatic updates](<#Install with automatic updates>).

Download `FastEdit-<version>-x86_64.flatpak` from [Releases](https://github.com/evandro777/FastEdit/releases), then execute:

```bash
flatpak install --user ~/Downloads/FastEdit-<version>-x86_64.flatpak
```

#### Install with automatic updates

This app is not in Flathub yet. You need to add this repository as a remote. Every release is also published as a Flatpak remote, so `flatpak update` (or your software centre) keeps the app updated.

```bash
flatpak remote-add --system --if-not-exists fastedit https://evandro777.github.io/FastEdit/fastedit.flatpakrepo
flatpak install --system fastedit io.github.evandro777.FastEdit
```

**`--system` vs `--user` matters for updates.** Linux Mint's Update Manager (and probably other software centres) only looks at *system-wide* Flatpaks; With `--user`, update by hand: `flatpak update --user`.

The remote is GPG-signed (system-wide installs refuse unsigned remotes), but the key lives in this same repository. It needs the Flathub remote for the runtime (`flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo`, with `--system` or `--user` to match).

#### Run from the terminal

Copy and paste this block into your terminal.

```bash
(
    set -eC
    launcher="$HOME/.local/bin/fastedit"
    mkdir -p "$HOME/.local/bin"
    printf '%s\n' '#!/bin/sh' 'exec flatpak run io.github.evandro777.FastEdit "$@"' > "$launcher"
    chmod +x "$launcher"
)
```

This creates `~/.local/bin/fastedit` and leaves any existing launcher in place. If that directory is missing from your `PATH`, add `export PATH="$HOME/.local/bin:$PATH"` to `~/.bashrc` or `~/.zshrc` and open a new terminal. Try `fastedit --version` or `fastedit "My Notes.md"`.

#### Cinnamon on Wayland

If FastEdit flickers on mixed-scale monitors, launch it with XWayland. This requires a working XWayland socket for the session's `DISPLAY`. Use the same command for later file opens to let FastEdit reuse a window on the current workspace when Cinnamon reports it.

```bash
flatpak run --nosocket=fallback-x11 --socket=x11 io.github.evandro777.FastEdit
```

### AppImage (with delta updates)

Download `FastEdit-<version>-x86_64.AppImage` from [Releases](https://github.com/evandro777/FastEdit/releases), then execute:

```bash
sudo chmod +x ~/Downloads/FastEdit-<version>-x86_64.AppImage
~/Downloads/FastEdit-<version>-x86_64.AppImage
```

It uses the fontconfig, xkbcommon and X11 libraries already on your system.

The AppImage does not update itself, but it has update information built in, so a tool such as [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) (`appimageupdatetool FastEdit-*.AppImage`), [Gear Lever](https://github.com/mijorus/gearlever) or [AppManager](https://github.com/kem-a/AppManager) downloads only the changed parts of the next release.

#### Run the AppImage from the terminal

Set the path on the first line to where you keep your AppImage, then copy and paste the block into your terminal.

```bash
bash -s -- "$HOME/Applications/FastEdit.AppImage" <<'SETUP'
set -eC
appimage=$(realpath -e -- "$1")
launcher="$HOME/.local/bin/fastedit"
test -f "$appimage"
mkdir -p "$HOME/.local/bin"
chmod +x "$appimage"
printf '#!/bin/bash\nexec %q "$@"\n' "$appimage" > "$launcher"
chmod +x "$launcher"
SETUP
```

This makes the AppImage executable and creates `~/.local/bin/fastedit`. If needed, add `export PATH="$HOME/.local/bin:$PATH"` to `~/.bashrc` or `~/.zshrc` and open a new terminal. Try `fastedit --version` or `fastedit "My Notes.md"`. If you move the AppImage or switch packages, remove the old launcher before running the setup block again.

## Other Fast apps

Made with the same look and the same light, fast approach:

- [FastApiClient](https://github.com/evandro777/FastApiClient): REST API client.
- [FastCheckup](https://github.com/evandro777/FastCheckup): inspect your Linux system and act on each finding.
- [FastClipboard](https://github.com/evandro777/FastClipboard): clipboard history.
- [FastClock](https://github.com/evandro777/FastClock): alarm, timer, stopwatch and Pomodoro.
- [FastMoji](https://github.com/evandro777/FastMoji): popup emoji picker.
- [FastProcMan](https://github.com/evandro777/FastProcMan): process manager.
- [FastSync](https://github.com/evandro777/FastSync): two-way cloud folder sync.

## Build & Configurations

[Build and configurations information](BUILD.md)

## Contributing and releases

See [`CONTRIBUTING.md`](CONTRIBUTING.md) to build, test and send a change, and [`RELEASING.md`](RELEASING.md) for how a release is cut. CI (format, clippy, tests, MSRV, packaging checks, and the AppImage and Flatpak builds) runs on every pull request.

## License

GPL-3.0-or-later. See [`LICENSE`](LICENSE).
