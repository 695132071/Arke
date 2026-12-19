//! Every cache Arke can throw away and rebuild, dropped from one place.
//!
//! [`drop_all`] runs when the last window closes (`resident::enter`) and when the system is short
//! of memory (`low_memory`). It empties the caches of `arke_core::droppable` (anything that needs
//! only the cache) and the ones registered here, which need the UI: decoded images are also held
//! in the windows' GPU memory, and GPUI's own caches belong to the `App`. Then it hands the heap's
//! free pages back to the system, since freeing the caches only helps the process's private
//! memory once the allocator lets go of the pages.
//!
//! A cache joins by calling [`register`] where it is made, so a new cache cannot be forgotten by
//! leaving it out of a list. A dropped cache must refill by itself when someone asks for it again.
//!
//! What is dropped: decoded thumbnails and previews, the compressed thumbnails in memory (the
//! disk cache stays), rendered PDF pages, the background image, and the network folder listings.
//! The disk cache, settings and what a window shows from its own state are not caches and stay.

use std::rc::Rc;

use gpui::{App, Global};

type Dropper = Rc<dyn Fn(&mut App)>;

/// The caches registered with the app, by name.
#[derive(Default)]
struct Registered(Vec<(&'static str, Dropper)>);

impl Global for Registered {}

/// Makes the cache `name` droppable: [`drop_all`] calls `drop` on the UI thread. Registering a
/// name again replaces its function, so a cache made more than once registers every time.
pub(crate) fn register(cx: &mut App, name: &'static str, drop: impl Fn(&mut App) + 'static) {
    let list = &mut cx.default_global::<Registered>().0;
    let drop: Dropper = Rc::new(drop);
    match list.iter_mut().find(|(known, _)| *known == name) {
        Some(slot) => slot.1 = drop,
        None => list.push((name, drop)),
    }
}

/// Names of the caches registered here (tests).
#[cfg(test)]
pub(crate) fn names(cx: &App) -> Vec<&'static str> {
    cx.try_global::<Registered>()
        .map(|list| list.0.iter().map(|(name, _)| *name).collect())
        .unwrap_or_default()
}

/// Empties every droppable cache, then gives the heap's free pages back.
///
/// Costs what freeing the caches costs, on the UI thread for the ones that hold images; the heap
/// is trimmed on a thread of its own after the images are gone from the windows' GPU memory (their
/// release is deferred to the end of the update, and this waits behind it). The log line says what
/// the process held before and after, for working out whether the trim is worth its time.
pub(crate) fn drop_all(cx: &mut App) {
    let before = crate::platform::sys::memory_use();
    let mut dropped = arke_core::droppable::drop_all();
    let ours: Vec<(&'static str, Dropper)> = cx
        .default_global::<Registered>()
        .0
        .iter()
        .map(|(name, drop)| (*name, Rc::clone(drop)))
        .collect();
    for (name, drop) in ours {
        drop(cx);
        dropped.push(name);
    }
    cx.defer(move |_| {
        arke_platform::spawn_thread("heap-release", move || {
            let freed = crate::platform::sys::memory_use();
            arke_platform::memory::release_heap_pages();
            let trimmed = crate::platform::sys::memory_use();
            log::info!(
                "dropped caches ({}): working set {} -> {} -> {} MB, commit {} -> {} -> {} MB \
                 (before, caches freed, heap trimmed)",
                dropped.join(", "),
                mib(before, |(_, ws, _, _)| ws),
                mib(freed, |(_, ws, _, _)| ws),
                mib(trimmed, |(_, ws, _, _)| ws),
                mib(before, |(_, _, _, commit)| commit),
                mib(freed, |(_, _, _, commit)| commit),
                mib(trimmed, |(_, _, _, commit)| commit),
            );
        });
    });
}

/// One figure of [`crate::platform::sys::memory_use`] in MiB for the log, "?" where the system
/// doesn't say.
fn mib(
    figures: Option<(u64, u64, u64, u64)>,
    pick: impl Fn((u64, u64, u64, u64)) -> u64,
) -> String {
    figures.map_or_else(|| "?".to_owned(), |all| (pick(all) >> 20).to_string())
}
