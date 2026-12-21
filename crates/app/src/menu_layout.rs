//! The order of the context menus' rows, as arranged in Settings › Context menu (#263, #1431,
//! #823).
//!
//! One order for every menu (a file's, a folder's, the blank space's, ...): each menu has only
//! some of the rows, and they come in this order, with a line where the order has one between
//! them. Lines with none of a menu's rows between them are one line there, and none goes at
//! either end.
//!
//! `Settings::menu_layout` holds it as text, one token per place: an entry's key (`open`, ...,
//! `cut`), `icon:<key>` for a button kept in the icon row, `-` for a line and `pin:<key>` for a
//! command of another program pinned to the menu (`Settings::menu_pinned`). It stays empty while
//! the menus are as built, so such a menu is drawn just as it is built. Tokens it doesn't know
//! (from a newer version, or edited by hand) are left out; an entry it doesn't mention (one added
//! since) goes right after the one before it in [`DEFAULT`], and a pinned command it doesn't place
//! right above "More options".
//!
//! The user's own commands (`custom_commands.rs`) are entries too, each by its key
//! (`cmd:<id>`), which every function here is given (`own`): one that is gone is left out, and one
//! the layout doesn't place goes above "More options" and the pinned commands not placed.
//!
//! The menus as built differ in their order (a file's "Add to favorites" is far down, a folder's
//! is near the top), so no one layout draws them all. The first change made to one of them starts
//! from the layout that draws that one as it was ([`of_menu`]): only what was changed changes in it.
//!
//! The places are worked out once when the setting changes ([`plan`]), not per menu: a menu is
//! sorted by them as it is made ([`arrange`]).

use std::cell::RefCell;
use std::rc::Rc;

/// Arke's own entries: each is a row of the menus (or a few rows that go together). No menu as
/// built has rows of one in two places, which a layout couldn't draw: `extract` is "Extract to"
/// and "Extract here" (`archive` is "Compress"), `panes` copying and moving to the other pane,
/// `target` a link's target and a file's location. Every other row is an entry of its own, so
/// each can be moved and turned off alone (#2240): `search_network` is a folder's "Add to
/// whole-PC search", `paste` and `undo` (Redo too) the rows of the folder's menu and the empty
/// space's, which have them in other places, and `move_place` to `secure` and `remove_recent` the
/// rows only a place's menu in the sidebar or on Home has.
pub(crate) const ENTRIES: [&str; 43] = [
    "open",
    "open_as_folder",
    "new_tab",
    "new",
    "paste",
    "undo",
    "view",
    "search_folder",
    "pin",
    "move_place",
    "rename_place",
    "hide_place",
    "disconnect",
    "eject",
    "format",
    "cleanup",
    "search_network",
    "forget",
    "secure",
    "terminal",
    "extract",
    "archive",
    "set_background",
    "import_settings",
    "move_new_folder",
    "panes",
    "new_window",
    "open_split",
    "paste_into",
    "target",
    "open_with",
    "shelf",
    "cloud",
    "copy_path",
    "relative_path",
    "reveal",
    "properties",
    "more_options",
    "remove_recent",
    "cut",
    "copy",
    "rename",
    "delete",
];

/// The entries that are buttons of the icon row as built, and can be rows instead.
pub(crate) const BUTTONS: [&str; 4] = ["cut", "copy", "rename", "delete"];

/// Entries that can be moved but not turned off.
pub(crate) const CORE: [&str; 6] = ["open", "new", "cut", "copy", "rename", "delete"];

/// A line between rows.
pub(crate) const LINE: &str = "-";
/// Before a button's key: it stays in the icon row.
const ICON: &str = "icon:";
/// Before a pinned command's key.
const PIN: &str = "pin:";

/// Before the name of another program's item in `Settings::menu_hidden`, beside the entries' keys.
const ITEM: &str = "item:";

/// How `Settings::menu_hidden` has the item of another program known by `name`, its pin key: the
/// same for every kind of file. Older versions know no such entry, and leave it as it is.
pub(crate) fn hidden_item(name: &str) -> String {
    format!("{ITEM}{name}")
}

/// The name of the other program's item that `hidden`, one of `Settings::menu_hidden`, stands for.
pub(crate) fn item_of(hidden: &str) -> Option<&str> {
    hidden.strip_prefix(ITEM).filter(|name| !name.is_empty())
}

/// The built-in layout: a folder's menu, top to bottom, with the entries other menus have where
/// they fit, in groups as there. It draws none of the others just as built; what a layout lacks is
/// added by it. Only lines every menu with the rows around them has are in it: the one below the
/// cloud's rows comes with them (`part_cloud_items`).
pub(crate) const DEFAULT: [&str; 54] = [
    "icon:cut",
    "icon:copy",
    "icon:rename",
    "icon:delete",
    "open",
    "open_as_folder",
    "new_tab",
    LINE,
    "new",
    "paste",
    "undo",
    "search_folder",
    LINE,
    "view",
    LINE,
    "pin",
    "move_place",
    "rename_place",
    "hide_place",
    "disconnect",
    "eject",
    "format",
    "cleanup",
    "search_network",
    "forget",
    "secure",
    "terminal",
    LINE,
    "extract",
    LINE,
    "set_background",
    LINE,
    "import_settings",
    LINE,
    "archive",
    "move_new_folder",
    LINE,
    "panes",
    LINE,
    "new_window",
    "open_split",
    "paste_into",
    "target",
    "open_with",
    "shelf",
    "cloud",
    "copy_path",
    "relative_path",
    "reveal",
    "properties",
    LINE,
    "more_options",
    LINE,
    "remove_recent",
];

/// One place of the layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Token {
    /// One of [`ENTRIES`], as a row (or rows) of its own, or a command of the user's by its key.
    Entry(&'static str),
    /// One of [`BUTTONS`], kept in the icon row.
    Icon(&'static str),
    Line,
    /// A command of another program pinned to the menu, by its pin key.
    Pin(String),
}

impl Token {
    /// The token `text` stands for; `None` for one this version doesn't know.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text == LINE {
            return Some(Self::Line);
        }
        if let Some(key) = text.strip_prefix(ICON) {
            return BUTTONS.iter().copied().find(|k| *k == key).map(Self::Icon);
        }
        if let Some(key) = text.strip_prefix(PIN) {
            return (!key.is_empty()).then(|| Self::Pin(key.to_owned()));
        }
        if crate::custom_commands::is_key(text) {
            return Some(Self::Entry(crate::custom_commands::intern(text)));
        }
        ENTRIES
            .iter()
            .copied()
            .find(|k| *k == text)
            .map(Self::Entry)
    }

    /// As stored.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Entry(key) => (*key).to_owned(),
            Self::Icon(key) => format!("{ICON}{key}"),
            Self::Line => LINE.to_owned(),
            Self::Pin(key) => format!("{PIN}{key}"),
        }
    }

    /// The entry it places, as a row or as a button.
    pub(crate) fn key(&self) -> Option<&'static str> {
        match self {
            Self::Entry(key) | Self::Icon(key) => Some(*key),
            Self::Line | Self::Pin(_) => None,
        }
    }
}

fn default_tokens() -> impl Iterator<Item = Token> {
    DEFAULT.iter().filter_map(|text| Token::parse(text))
}

/// `stored` as a whole layout, with the user's commands `own` and the commands `pinned` now: the
/// tokens it knows, each entry and pinned command once (one no longer there or pinned left out);
/// each entry it doesn't mention right after the one before it in [`DEFAULT`]; each of `own` and
/// then of `pinned` it doesn't place right above "More options", in order. Empty `stored` is
/// [`DEFAULT`].
pub(crate) fn resolve(stored: &[String], own: &[&'static str], pinned: &[String]) -> Vec<Token> {
    let given: Vec<Token> = if stored.is_empty() {
        default_tokens().collect()
    } else {
        stored
            .iter()
            .filter_map(|text| Token::parse(text))
            .collect()
    };
    let mut layout: Vec<Token> = Vec::with_capacity(DEFAULT.len() + pinned.len());
    for token in given {
        let taken = match &token {
            Token::Line => false,
            Token::Pin(key) => !pinned.contains(key) || layout.contains(&token),
            Token::Entry(key) if crate::custom_commands::is_key(key) => {
                !own.contains(key) || layout.contains(&token)
            }
            Token::Entry(key) | Token::Icon(key) => layout.iter().any(|t| t.key() == Some(*key)),
        };
        if !taken {
            layout.push(token);
        }
    }
    let mut before: Option<&'static str> = None;
    for token in default_tokens() {
        let Some(key) = token.key() else {
            continue;
        };
        if !layout.iter().any(|t| t.key() == Some(key)) {
            let at = before
                .and_then(|b| layout.iter().position(|t| t.key() == Some(b)))
                .map_or(0, |at| at + 1);
            layout.insert(at, token);
        }
        before = Some(key);
    }
    add_above_more(&mut layout, own, pinned);
    layout
}

/// Puts each of the user's commands `own` and of the commands `pinned` that `layout` lacks right
/// above "More options", in order.
fn add_above_more(layout: &mut Vec<Token>, own: &[&'static str], pinned: &[String]) {
    let missing: Vec<Token> = (own.iter().map(|key| Token::Entry(key)))
        .chain(pinned.iter().cloned().map(Token::Pin))
        .filter(|token| !layout.contains(token))
        .collect();
    let more = place_of(layout, "more_options").unwrap_or(layout.len());
    layout.splice(more..more, missing);
}

/// The layout that draws a menu just as it is built: its `rows`, top to bottom, with its lines, and
/// the user's commands `own` and the commands `pinned` right above "More options". The entries it
/// hasn't are put where they change nothing in it, and as little as can be in the menus that have
/// them ([`add_missing`]).
pub(crate) fn of_menu(
    rows: impl IntoIterator<Item = Slot>,
    own: &[&'static str],
    pinned: &[String],
) -> Vec<Token> {
    let mut shown: Vec<Token> = Vec::with_capacity(DEFAULT.len());
    for row in rows {
        match row {
            Slot::Entry(key) if !shown.contains(&Token::Entry(key)) => {
                shown.push(Token::Entry(key));
            }
            Slot::Line if !matches!(shown.last(), None | Some(Token::Line)) => {
                shown.push(Token::Line);
            }
            Slot::Entry(_) | Slot::Line | Slot::Follow => {}
            Slot::Last => break,
        }
    }
    while shown.last() == Some(&Token::Line) {
        shown.pop();
    }
    add_missing(&mut shown);
    add_above_more(&mut shown, own, pinned);
    let mut layout: Vec<Token> = BUTTONS.iter().map(|key| Token::Icon(key)).collect();
    layout.extend(shown);
    layout
}

/// Where the entry `key` is in `layout`.
fn place_of(layout: &[Token], key: &str) -> Option<usize> {
    layout.iter().position(|token| token.key() == Some(key))
}

/// Puts the entries `layout`, a menu's rows and lines, lacks into it. One goes beside the entries it
/// is in a group with in [`DEFAULT`]; when the menu has none of them, in a group of its own after
/// the group before it there. A line only goes where there is one already, so that the menu itself
/// has no more of them.
///
/// "Add to favorites", the terminal and "Open in new window" are in another place in each menu.
/// They go where a file's menu has the first, where a folder's has the last, and nothing goes by
/// them. The rows only a place's menu has (`move_place` to `secure`, with "Add to whole-PC
/// search" among them) go one under the other below "Add to favorites", as that menu has them,
/// and the terminal below them; "Open in split pane" is right under "Open in new window".
fn add_missing(layout: &mut Vec<Token>) {
    /// Each with the entry it goes beside, and whether below (1) or above it (0). Each goes right
    /// under its entry, so the chain is done in order, the terminal after it.
    const APART: [(&str, &str, usize); 15] = [
        ("pin", "open_with", 1),
        ("move_place", "pin", 1),
        ("rename_place", "move_place", 1),
        ("hide_place", "rename_place", 1),
        ("disconnect", "hide_place", 1),
        ("eject", "disconnect", 1),
        ("format", "eject", 1),
        ("cleanup", "format", 1),
        ("search_network", "cleanup", 1),
        ("forget", "search_network", 1),
        ("secure", "forget", 1),
        ("terminal", "secure", 1),
        ("new_window", "target", 0),
        ("open_split", "new_window", 1),
        ("paste_into", "open_split", 1),
    ];
    let mut before: Option<&str> = None;
    for group in DEFAULT.split(|text| *text == LINE) {
        let group: Vec<&'static str> = group
            .iter()
            .copied()
            .filter(|key| !key.starts_with(ICON) && APART.iter().all(|(apart, ..)| apart != key))
            .collect();
        for (ix, &key) in group.iter().enumerate() {
            if place_of(layout, key).is_none() {
                let above = ix.checked_sub(1).and_then(|up| place_of(layout, group[up]));
                let below = group[ix + 1..]
                    .iter()
                    .find_map(|later| place_of(layout, later));
                let entry = Token::Entry(key);
                if let Some(at) = above.map(|at| at + 1).or(below) {
                    layout.insert(at, entry);
                } else if let Some(at) = before.and_then(|key| place_of(layout, key)) {
                    let end = end_of_group(layout, at);
                    layout.splice(end..end, [Token::Line, entry]);
                } else {
                    layout.splice(0..0, [entry, Token::Line]);
                }
            }
            before = Some(key);
        }
    }
    for (key, beside, below) in APART {
        if place_of(layout, key).is_none() {
            let at = place_of(layout, beside).map_or(layout.len(), |at| at + below);
            layout.insert(at, Token::Entry(key));
        }
    }
}

/// Where the group the token at `at` of `layout` is in ends: its line, or the end.
fn end_of_group(layout: &[Token], at: usize) -> usize {
    layout[at..]
        .iter()
        .position(|token| *token == Token::Line)
        .map_or(layout.len(), |n| at + n)
}

/// `layout` without the line at `line` as a menu that has the entries `shown` shows it: what it has
/// above and below the line is one group. Between them the layout may have groups that menu has
/// none of, with lines of their own: they go after the group, so the menus that have them keep
/// them.
pub(crate) fn without_line(
    layout: &[Token],
    line: usize,
    shown: impl Fn(&Token) -> bool,
) -> Vec<Token> {
    let above = layout[..line].iter().rposition(&shown);
    let below = layout[line..].iter().position(&shown).map(|n| line + n);
    let (Some(above), Some(below)) = (above, below) else {
        return [&layout[..line], &layout[line + 1..]].concat();
    };
    let is_line = |token: &Token| *token == Token::Line;
    let between = &layout[above..below];
    let first = between.iter().position(is_line).map_or(line, |n| above + n);
    let last = between
        .iter()
        .rposition(is_line)
        .map_or(line, |n| above + n);
    let end = end_of_group(layout, below);
    [
        &layout[..first],
        &layout[last + 1..end],
        &layout[first..last],
        &layout[end..],
    ]
    .concat()
}

/// What to store for `layout`: nothing while it is `built`, the one of the menu it was made from.
pub(crate) fn stored(layout: &[Token], built: &[Token]) -> Vec<String> {
    if layout == built {
        Vec::new()
    } else {
        layout.iter().map(Token::text).collect()
    }
}

/// `layout` with the token at `from` moved right after the one at `after`, or, with nothing
/// above it, right before the one at `before`; to the end with neither. A row let go between two
/// rows of a menu goes so (#1431): every menu's order is this one.
pub(crate) fn dropped(
    layout: &[Token],
    from: usize,
    after: Option<usize>,
    before: Option<usize>,
) -> Vec<Token> {
    let mut out = layout.to_vec();
    if from >= out.len() || after == Some(from) || (after.is_none() && before == Some(from)) {
        return out;
    }
    let token = out.remove(from);
    let shifted = |at: usize| if at > from { at - 1 } else { at };
    let at = match (after, before) {
        (Some(after), _) => shifted(after) + 1,
        (None, Some(before)) => shifted(before),
        (None, None) => out.len(),
    };
    out.insert(at.min(out.len()), token);
    out
}

/// Where a row goes: its index in the layout (rows sort by it), and the group it is in (a line
/// goes between rows of different groups).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) at: u16,
    pub(crate) group: u16,
}

/// A layout, ready to sort menus by.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Each entry that is a row, by key.
    rows: Vec<(&'static str, Place)>,
    /// The buttons kept in the icon row, in its order.
    icons: Vec<&'static str>,
    /// Each pinned command, by pin key, in the layout's order.
    pins: Vec<(String, Place)>,
}

impl Plan {
    pub(crate) fn of(layout: &[Token]) -> Self {
        let (mut rows, mut icons, mut pins) = (Vec::new(), Vec::new(), Vec::new());
        let mut group: u16 = 0;
        for (at, token) in layout.iter().enumerate() {
            let place = Place {
                at: u16::try_from(at).unwrap_or(u16::MAX),
                group,
            };
            match token {
                Token::Line => group = group.saturating_add(1),
                Token::Entry(key) => rows.push((*key, place)),
                Token::Icon(key) => icons.push(*key),
                Token::Pin(key) => pins.push((key.clone(), place)),
            }
        }
        Self { rows, icons, pins }
    }

    /// Where the rows of entry `key` go; `None` for one kept in the icon row.
    pub(crate) fn place(&self, key: &str) -> Option<Place> {
        self.rows
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, place)| *place)
    }

    /// The buttons kept in the icon row, in its order.
    pub(crate) fn icons(&self) -> &[&'static str] {
        &self.icons
    }

    /// Whether button `key` stays in the icon row.
    pub(crate) fn is_icon(&self, key: &str) -> bool {
        self.icons.contains(&key)
    }

    /// The pinned commands, by pin key, with their places, in the layout's order.
    pub(crate) fn pins(&self) -> &[(String, Place)] {
        &self.pins
    }
}

/// What [`plan`] was last asked about, and the plan it made of it.
#[derive(Default)]
struct Cached {
    stored: Vec<String>,
    own: Vec<&'static str>,
    pinned: Vec<String>,
    plan: Option<Rc<Plan>>,
    /// How many plans were made.
    made: usize,
}

thread_local! {
    static PLAN: RefCell<Cached> = RefCell::default();
}

/// The plan of `stored` with the user's commands `own` and the commands `pinned` now, or `None`
/// while the menus are as built (nothing to rearrange). Worked out again only when one of them
/// changed since the last call.
pub(crate) fn plan(stored: &[String], own: &[&'static str], pinned: &[String]) -> Option<Rc<Plan>> {
    if stored.is_empty() {
        return None;
    }
    PLAN.with_borrow_mut(|last| {
        if last.stored != stored || last.own != own || last.pinned != pinned || last.plan.is_none()
        {
            *last = Cached {
                stored: stored.to_vec(),
                own: own.to_vec(),
                pinned: pinned.to_vec(),
                plan: Some(Rc::new(Plan::of(&resolve(stored, own, pinned)))),
                made: last.made + 1,
            };
        }
        last.plan.clone()
    })
}

/// How many plans [`plan`] has worked out on this thread: opening menus makes none while the
/// setting stays as it is.
#[cfg(test)]
pub(crate) fn plans_made() -> usize {
    PLAN.with_borrow(|last| last.made)
}

/// What a row of a menu is to the layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A row of one of [`ENTRIES`] (one the plan has no row for counts as [`Slot::Follow`]).
    Entry(&'static str),
    /// No entry of its own: goes with the row before it.
    Follow,
    /// Stays at the end (the icon row).
    Last,
    Line,
}

/// `entries`, as a menu is built, in the order of `plan`, with its lines from `line`. Rows of one
/// entry, and the rows following them, keep their order. Of the built lines only the ones above a
/// row that follows stay (a drive's own rows, below "Add to favorites"): the plan knows nothing of
/// them.
pub(crate) fn arrange<T>(
    entries: Vec<T>,
    plan: &Plan,
    slot: impl Fn(&T) -> Slot,
    line: impl Fn() -> T,
) -> Vec<T> {
    // (place, whether a line of its own is above it, row)
    let mut placed: Vec<(Place, bool, T)> = Vec::with_capacity(entries.len());
    let mut last: Vec<T> = Vec::new();
    let mut place = Place { at: 0, group: 0 };
    let mut parted = false;
    for entry in entries {
        let at = match slot(&entry) {
            Slot::Line => {
                parted = true;
                continue;
            }
            Slot::Last => {
                last.push(entry);
                continue;
            }
            Slot::Entry(key) => plan.place(key),
            Slot::Follow => None,
        };
        place = at.unwrap_or(place);
        placed.push((place, parted && at.is_none(), entry));
        parted = false;
    }
    // Stable: the rows of one entry, and the ones following it, stay together and in order.
    placed.sort_by_key(|(place, ..)| place.at);
    let mut out = Vec::with_capacity(placed.len() + last.len() + 8);
    let mut group = None;
    for (place, parted, entry) in placed {
        if group.is_some_and(|g| g != place.group || parted) {
            out.push(line());
        }
        group = Some(place.group);
        out.push(entry);
    }
    if !last.is_empty() {
        if !out.is_empty() {
            out.push(line());
        }
        out.extend(last);
    }
    out
}

/// Where each pinned command of `plan` is drawn among `entries` as [`arrange`] left them: before
/// the row at the index given, never past `limit` ("More options", which the commands come from).
/// One placed in a group of its own joins the group before it. In the plan's order.
pub(crate) fn pin_spots<T>(
    entries: &[T],
    limit: usize,
    plan: &Plan,
    slot: impl Fn(&T) -> Slot,
) -> Vec<(usize, String)> {
    let limit = limit.min(entries.len());
    // Each row's place up to "More options" (lines have none).
    let mut places: Vec<Option<Place>> = Vec::with_capacity(limit + 1);
    let mut place = Place { at: 0, group: 0 };
    for entry in entries.iter().take(limit + 1) {
        match slot(entry) {
            Slot::Line | Slot::Last => {
                places.push(None);
                continue;
            }
            Slot::Entry(key) => {
                if let Some(at) = plan.place(key) {
                    place = at;
                }
            }
            Slot::Follow => {}
        }
        places.push(Some(place));
    }
    plan.pins()
        .iter()
        .map(|(key, pin)| {
            let mut at = (0..limit)
                .find(|&ix| places[ix].is_some_and(|p| p.at > pin.at))
                .unwrap_or(limit);
            // Right under a line: below it in the next row's group, else above it.
            let next_group = places.get(at).copied().flatten().map(|p| p.group);
            if at > 0 && places[at - 1].is_none() && next_group != Some(pin.group) {
                at -= 1;
            }
            (at, key.clone())
        })
        .collect()
}

/// The layout that draws the menus as the order `order` of Arke 0.13 and earlier (`menu_order`)
/// did: the same order, the icon row as it was, and lines where Settings' preview of a folder's
/// menu had them; nothing for the built-in order. Entries a folder's menu doesn't have join the
/// group of the entry before them.
pub(crate) fn from_old_order(order: &[String]) -> Vec<String> {
    use crate::menu_order::Slot as Old;
    /// A folder's menu as that preview drew it (`None`: a line).
    const FOLDER: [Option<&str>; 21] = [
        Some("open"),
        Some("new_tab"),
        None,
        Some("new"),
        Some("search_folder"),
        None,
        Some("pin"),
        Some("terminal"),
        None,
        Some("archive"),
        Some("move_new_folder"),
        None,
        Some("new_window"),
        Some("open_with"),
        Some("shelf"),
        Some("copy_path"),
        Some("relative_path"),
        Some("reveal"),
        Some("properties"),
        None,
        Some("more_options"),
    ];
    let full = crate::menu_order::resolve(order);
    let Some(ranks) = crate::menu_order::ranks_of(&full) else {
        return Vec::new();
    };
    let shown = crate::menu_order::arrange(
        FOLDER.to_vec(),
        ranks,
        |row| row.map_or(Old::Separator, Old::Key),
        || None,
    );
    let mut groups: Vec<(&str, usize)> = Vec::with_capacity(FOLDER.len());
    let mut group = 0;
    for row in shown {
        match row {
            None => group += 1,
            Some(key) => groups.push((key, group)),
        }
    }
    let mut layout: Vec<String> = BUTTONS.iter().map(|key| format!("{ICON}{key}")).collect();
    let mut last = None;
    for key in full {
        let group = groups
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, group)| *group)
            .or(last)
            .unwrap_or(0);
        if last.is_some_and(|l| l != group) {
            layout.push(LINE.to_owned());
        }
        last = Some(group);
        // The rows that went with the entry then, and are entries of their own now.
        if key == "archive" {
            layout.push("extract".to_owned());
        }
        layout.push(key.to_owned());
        match key {
            "move_new_folder" => layout.push("panes".to_owned()),
            "new_window" => layout.push("target".to_owned()),
            _ => {}
        }
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::{
        BUTTONS, DEFAULT, ENTRIES, LINE, Plan, Slot, Token, arrange, dropped, from_old_order,
        pin_spots, plans_made, stored, without_line,
    };

    // Without commands of the user's own, as most of these are.
    fn resolve(stored: &[String], pinned: &[String]) -> Vec<Token> {
        super::resolve(stored, &[], pinned)
    }

    fn of_menu(rows: impl IntoIterator<Item = Slot>, pinned: &[String]) -> Vec<Token> {
        super::of_menu(rows, &[], pinned)
    }

    fn plan(stored: &[String], pinned: &[String]) -> Option<std::rc::Rc<Plan>> {
        super::plan(stored, &[], pinned)
    }

    /// The user's commands go above "More options" and what is pinned, stay where they were put,
    /// and leave the layout with the command.
    #[test]
    fn the_users_commands_are_entries_of_the_layout() {
        let (one, two) = ("cmd:1", "cmd:2");
        let pinned = texts(&["A"]);
        let tokens = super::resolve(&[], &[one, two], &pinned);
        let more = tokens
            .iter()
            .position(|t| *t == Token::Entry("more_options"))
            .unwrap();
        assert_eq!(
            tokens[more - 3..more],
            [Token::Entry(one), Token::Entry(two), Token::Pin("A".into())]
        );
        let placed = texts(&["open", "cmd:2", "cmd:9", "new_tab"]);
        let tokens = super::resolve(&placed, &[one, two], &pinned);
        assert_eq!(tokens.iter().filter(|t| t.key() == Some(two)).count(), 1);
        assert_eq!(
            tokens.iter().position(|t| t.key() == Some(two)),
            tokens
                .iter()
                .position(|t| t.key() == Some("open_as_folder"))
                .map(|at| at + 1)
        );
        assert!(tokens.iter().all(|t| t.key() != Some("cmd:9")));
        let made = super::plan(&placed, &[one, two], &[]).unwrap();
        assert!(made.place(one).is_some() && made.place(two).is_some());
        assert!(
            super::plan(&placed, &[one], &[])
                .unwrap()
                .place(two)
                .is_none()
        );
    }

    #[test]
    fn a_dropped_token_goes_right_after_the_one_above() {
        let tokens = |texts: &[&str]| -> Vec<Token> {
            texts.iter().filter_map(|t| Token::parse(t)).collect()
        };
        let layout = tokens(&["open", "new_tab", LINE, "new", "shelf"]);
        // Shelf let go between Open and New tab: right after Open.
        assert_eq!(
            dropped(&layout, 4, Some(0), Some(1)),
            tokens(&["open", "shelf", "new_tab", LINE, "new"])
        );
        // Open let go after New.
        assert_eq!(
            dropped(&layout, 0, Some(3), Some(4)),
            tokens(&["new_tab", LINE, "new", "open", "shelf"])
        );
        // Nothing above: before the one below.
        assert_eq!(
            dropped(&layout, 4, None, Some(0)),
            tokens(&["shelf", "open", "new_tab", LINE, "new"])
        );
        // Right after itself: as it was.
        assert_eq!(dropped(&layout, 1, Some(1), Some(2)), layout);
    }

    fn texts(tokens: &[&str]) -> Vec<String> {
        tokens.iter().map(ToString::to_string).collect()
    }

    fn layout(tokens: &[&str], pinned: &[&str]) -> Plan {
        Plan::of(&resolve(&texts(tokens), &texts(pinned)))
    }

    /// A row's label and slot (`"-"` a line, `"[]"` the icon row, `None` a row that follows).
    type Row = (&'static str, Option<&'static str>);

    fn slot(row: &Row) -> Slot {
        match row.1 {
            Some("-") => Slot::Line,
            Some("[]") => Slot::Last,
            Some(key) => Slot::Entry(key),
            None => Slot::Follow,
        }
    }

    fn arranged(rows: &[Row], plan: &Plan) -> Vec<&'static str> {
        arrange(rows.to_vec(), plan, slot, || ("—", Some("-")))
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    }

    /// A folder's menu, shortened, as built.
    const FOLDER: [Row; 14] = [
        ("Open", Some("open")),
        ("New tab", Some("new_tab")),
        ("—", Some("-")),
        ("New", Some("new")),
        ("Search", Some("search_folder")),
        ("—", Some("-")),
        ("Pin", Some("pin")),
        ("Search network", Some("search_network")),
        ("Terminal", Some("terminal")),
        ("—", Some("-")),
        ("Copy path", Some("copy_path")),
        ("Properties", Some("properties")),
        ("—", Some("-")),
        ("[]", Some("[]")),
    ];

    /// The blank space's menu, shortened, as built.
    const BACKGROUND: [Row; 9] = [
        ("New", Some("new")),
        ("Paste", Some("paste")),
        ("Undo", Some("undo")),
        ("—", Some("-")),
        ("View", Some("view")),
        ("Refresh", Some("view")),
        ("—", Some("-")),
        ("Copy path", Some("copy_path")),
        ("Properties", Some("properties")),
    ];

    #[test]
    fn every_entry_and_button_is_in_the_default_once() {
        let tokens = resolve(&[], &[]);
        for key in ENTRIES {
            assert_eq!(
                tokens.iter().filter(|t| t.key() == Some(key)).count(),
                1,
                "{key}"
            );
        }
        for key in BUTTONS {
            assert!(tokens.contains(&Token::Icon(key)), "{key}");
        }
        assert_eq!(tokens.len(), DEFAULT.len());
        // Every token reads back as it was written.
        for text in DEFAULT {
            assert_eq!(Token::parse(text).map(|t| t.text()).as_deref(), Some(text));
        }
    }

    #[test]
    fn stored_layouts_load_leniently() {
        // Unknown and repeated tokens are left out, a button given as icon and row counts once.
        let tokens = resolve(
            &texts(&[
                "properties",
                "bogus",
                "open",
                "properties",
                "cut",
                "icon:cut",
            ]),
            &[],
        );
        let at = |token: &Token| tokens.iter().position(|t| t == token);
        assert!(at(&Token::Entry("properties")).unwrap() < at(&Token::Entry("open")).unwrap());
        assert!(at(&Token::Entry("cut")).is_some(), "cut is a row");
        assert!(at(&Token::Icon("cut")).is_none());
        assert_eq!(
            tokens.iter().filter(|t| t.key().is_some()).count(),
            ENTRIES.len()
        );
        // An entry added in a later version (here: shelf, left out): right after the one before
        // it in the default, wherever that went.
        let saved: Vec<&str> = DEFAULT.iter().copied().filter(|t| *t != "shelf").collect();
        let tokens = resolve(&texts(&saved), &[]);
        let at = tokens
            .iter()
            .position(|t| *t == Token::Entry("open_with"))
            .unwrap();
        assert_eq!(tokens[at + 1], Token::Entry("shelf"));
    }

    /// The rows that were not entries of their own once (#2240): each went with the row before it.
    const ONCE_FOLLOWING: [&str; 16] = [
        "open_as_folder",
        "open_split",
        "paste_into",
        "paste",
        "undo",
        "move_place",
        "rename_place",
        "hide_place",
        "disconnect",
        "eject",
        "format",
        "cleanup",
        "search_network",
        "forget",
        "secure",
        "remove_recent",
    ];

    /// #2240: every row is an entry of its own. A layout saved before the rows that went with
    /// another had a key has each right after the entry before it in the default, wherever that
    /// went; moving one row moves only that row.
    #[test]
    fn every_row_is_its_own_entry() {
        let before: Vec<&str> = DEFAULT
            .iter()
            .copied()
            .filter(|t| !ONCE_FOLLOWING.contains(t))
            .collect();
        let tokens = resolve(&texts(&before), &[]);
        let at = |tokens: &[Token], key: &str| tokens.iter().position(|t| t.key() == Some(key));
        for key in ONCE_FOLLOWING {
            let ix = DEFAULT.iter().position(|t| *t == key).unwrap();
            let above = DEFAULT[..ix].iter().rev().find(|t| **t != LINE).unwrap();
            assert_eq!(
                at(&tokens, key),
                at(&tokens, above).map(|at| at + 1),
                "{key} loads right after {above}"
            );
        }
        // Favorites kept the place it was dragged to; the rows that went with it came after it.
        let mut moved = before.clone();
        let pin = moved.iter().position(|t| *t == "pin").unwrap();
        moved.remove(pin);
        moved.insert(1, "pin");
        let tokens = resolve(&texts(&moved), &[]);
        assert_eq!(at(&tokens, "pin"), Some(1));
        assert_eq!(at(&tokens, "move_place"), Some(2));
        // Only the search row dragged to the top.
        let mut only = DEFAULT.to_vec();
        let net = only.iter().position(|t| *t == "search_network").unwrap();
        only.remove(net);
        only.insert(0, "search_network");
        let rows = arranged(&FOLDER, &layout(&only, &[]));
        assert_eq!(rows[0], "Search network");
        let pin = rows.iter().position(|r| *r == "Pin").unwrap();
        assert_eq!(rows[pin + 1], "Terminal", "Pin stayed where it was");
    }

    #[test]
    fn pinned_commands_go_above_more_options_unless_placed() {
        let pinned = texts(&["A", "B"]);
        let tokens = resolve(&[], &pinned);
        let more = tokens
            .iter()
            .position(|t| *t == Token::Entry("more_options"))
            .unwrap();
        assert_eq!(tokens[more - 2], Token::Pin("A".into()));
        assert_eq!(tokens[more - 1], Token::Pin("B".into()));
        // Placed: where it was put. One no longer pinned is left out.
        let tokens = resolve(&texts(&["open", "pin:B", "pin:Gone", "new_tab"]), &pinned);
        let open = tokens
            .iter()
            .position(|t| *t == Token::Entry("open"))
            .unwrap();
        // "Open as folder" is an entry the layout doesn't mention: right after Open, as in the
        // default, before the pin placed there.
        assert_eq!(tokens[open + 1], Token::Entry("open_as_folder"));
        assert_eq!(tokens[open + 2], Token::Pin("B".into()));
        assert!(!tokens.contains(&Token::Pin("Gone".into())));
        assert!(tokens.contains(&Token::Pin("A".into())));
        // The layout of the menu as built stores nothing.
        let built = resolve(&[], &pinned);
        assert!(stored(&built, &built).is_empty());
        assert!(!stored(&tokens, &built).is_empty());
    }

    fn written(layout: &[Token]) -> String {
        layout.iter().map(Token::text).collect::<Vec<_>>().join(" ")
    }

    /// A menu's rows make the layout that draws it as it is; what it hasn't is in groups of its
    /// own, or beside the entries it belongs to.
    #[test]
    fn a_menu_makes_the_layout_that_draws_it() {
        let layout = of_menu(BACKGROUND.iter().map(slot), &texts(&["A"]));
        assert_eq!(
            written(&layout),
            "icon:cut icon:copy icon:rename icon:delete open open_as_folder new_tab \
             - new paste undo search_folder - view \
             - extract - set_background - import_settings - archive move_new_folder - panes \
             - new_window open_split paste_into target open_with pin move_place rename_place hide_place \
             disconnect eject format cleanup search_network forget secure terminal shelf cloud \
             copy_path relative_path reveal properties - pin:A more_options - remove_recent"
        );
        let built: Vec<&str> = BACKGROUND.iter().map(|(label, _)| *label).collect();
        assert_eq!(arranged(&BACKGROUND, &Plan::of(&layout)), built);
        let layout = of_menu(FOLDER.iter().map(slot), &[]);
        let built: Vec<&str> = FOLDER.iter().map(|(label, _)| *label).collect();
        assert_eq!(arranged(&FOLDER, &Plan::of(&layout)), built);
    }

    /// The line a menu shows between two of its rows stands for all the lines between them: taken
    /// away, they are one group, and the groups it hasn't come after them.
    #[test]
    fn a_line_taken_away_joins_what_the_menu_shows() {
        let layout: Vec<Token> = ["open", "new_tab", LINE, "new", LINE, "shelf", "cloud", LINE]
            .iter()
            .chain(&["properties"])
            .filter_map(|text| Token::parse(text))
            .collect();
        let shown = |token: &Token| matches!(token.key(), Some("open" | "shelf" | "properties"));
        assert_eq!(
            written(&without_line(&layout, 4, shown)),
            "open new_tab shelf cloud - new - properties"
        );
        assert_eq!(
            written(&without_line(&layout, 7, shown)),
            "open new_tab - new - shelf cloud properties"
        );
    }

    #[test]
    fn a_moved_entry_takes_the_lines_of_the_layout() {
        // Copy path right under Open: in Open's group, and its own group keeps Properties.
        let plan = layout(
            &[
                "open",
                "copy_path",
                "new_tab",
                LINE,
                "new",
                "search_folder",
                LINE,
                "pin",
                "terminal",
                LINE,
                "properties",
            ],
            &[],
        );
        assert_eq!(
            arranged(&FOLDER, &plan),
            [
                "Open",
                "Copy path",
                "New tab",
                "—",
                "New",
                "Search",
                "—",
                "Pin",
                "Search network",
                "Terminal",
                "—",
                "Properties",
                "—",
                "[]"
            ]
        );
        // A line of its own between Copy path and Open: drawn, as the layout has it (Properties,
        // if the layout didn't have it, would go right after Copy path, as built).
        let plan = layout(
            &["copy_path", LINE, "open", "new_tab", LINE, "properties"],
            &[],
        );
        assert_eq!(
            arranged(&FOLDER, &plan)[..4],
            ["Copy path", "—", "Open", "New tab"]
        );
    }

    #[test]
    fn lines_between_rows_a_menu_lacks_are_one_or_none() {
        // The default: the blank space keeps its groups, View's being of its own.
        let plan = Plan::of(&resolve(&[], &[]));
        assert_eq!(
            arranged(&BACKGROUND, &plan),
            [
                "New",
                "Paste",
                "Undo",
                "—",
                "View",
                "Refresh",
                "—",
                "Copy path",
                "Properties"
            ]
        );
        // Copy path moved between Open and New tab, which the blank space hasn't: there it
        // comes first, in a group of its own.
        let mut moved: Vec<&str> = DEFAULT
            .iter()
            .copied()
            .filter(|t| *t != "copy_path")
            .collect();
        let open = moved.iter().position(|t| *t == "open").unwrap();
        moved.insert(open + 1, "copy_path");
        let plan = layout(&moved, &[]);
        assert_eq!(
            arranged(&BACKGROUND, &plan)[..5],
            ["Copy path", "—", "New", "Paste", "Undo"]
        );
        // No line at either end, and none twice.
        let plan = layout(&[LINE, LINE, "new", LINE, LINE, "view", LINE], &[]);
        let rows = arranged(&BACKGROUND, &plan);
        assert_ne!(rows.first(), Some(&"—"));
        assert!(rows.windows(2).all(|w| w != ["—", "—"]), "{rows:?}");
    }

    #[test]
    fn pinned_commands_are_placed_among_the_rows() {
        // A pin between Open and New tab, one at the end of Terminal's group, one not placed.
        let plan = layout(
            &[
                "open",
                "pin:A",
                "new_tab",
                LINE,
                "pin",
                "terminal",
                "pin:B",
                LINE,
                "more_options",
            ],
            &["A", "B", "C"],
        );
        let rows: [Row; 9] = [
            ("Open", Some("open")),
            ("New tab", Some("new_tab")),
            ("—", Some("-")),
            ("Pin", Some("pin")),
            ("Terminal", Some("terminal")),
            ("—", Some("-")),
            ("More", Some("more_options")),
            ("—", Some("-")),
            ("[]", Some("[]")),
        ];
        let more = 6;
        assert_eq!(
            pin_spots(&rows, more, &plan, slot),
            [
                (1, "A".to_owned()),
                (5, "B".to_owned()),
                (6, "C".to_owned())
            ]
        );
        // Never past "More options".
        let plan = layout(
            &[
                "open",
                "new_tab",
                LINE,
                "pin",
                "terminal",
                LINE,
                "more_options",
                "pin:A",
            ],
            &["A"],
        );
        assert_eq!(
            pin_spots(&rows, more, &plan, slot),
            [(more, "A".to_owned())]
        );
    }

    #[test]
    fn the_plan_is_made_once_per_setting() {
        let stored = texts(&["properties", "open"]);
        let made = plans_made();
        let first = plan(&stored, &[]).unwrap();
        for _ in 0..100 {
            assert!(std::rc::Rc::ptr_eq(&first, &plan(&stored, &[]).unwrap()));
        }
        assert_eq!(plans_made(), made + 1, "made once for a hundred menus");
        assert!(plan(&[], &[]).is_none(), "the menus as built");
        plan(&stored, &texts(&["A"])).unwrap();
        assert_eq!(plans_made(), made + 2, "again when a command is pinned");
    }

    #[test]
    fn the_old_order_keeps_what_the_preview_showed() {
        assert!(from_old_order(&[]).is_empty());
        let built: Vec<String> = crate::menu_order::DEFAULT
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(from_old_order(&built).is_empty(), "the built-in order");
        // Properties had been dragged to the top: it joined Open's group.
        let mut order = built;
        let at = order.iter().position(|k| k == "properties").unwrap();
        let properties = order.remove(at);
        order.insert(0, properties);
        let tokens = from_old_order(&order);
        assert_eq!(
            tokens[..8],
            texts(&[
                "icon:cut",
                "icon:copy",
                "icon:rename",
                "icon:delete",
                "properties",
                "open",
                "new_tab",
                LINE
            ])
        );
        // View, which a folder's menu hasn't, stays with New, the entry before it.
        let new = tokens.iter().position(|t| t == "new").unwrap();
        assert_eq!(tokens[new + 1], "view");
        // Everything is placed once.
        let resolved = resolve(&tokens, &[]);
        assert_eq!(
            resolved.iter().filter(|t| t.key().is_some()).count(),
            ENTRIES.len()
        );
    }
}
