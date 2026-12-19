//! The system's "memory is low" signal, on the UI thread.
//!
//! [`watch`] (called once at startup) listens through `arke_platform::memory` and, each time the
//! system runs short of memory, runs every subscriber on the UI thread. The first subscriber is
//! `droppable::drop_all`. Anything else that can give memory back when asked (a window's swap
//! chain, say) joins with [`subscribe`] and is called the same way: once per time memory ran short,
//! and again only after memory was plentiful in between, so a subscriber need not guard against
//! being called in a storm.
//!
//! A subscriber should free what it can rebuild and return quickly: the UI thread is waiting.

use std::rc::Rc;

use gpui::{App, Global};

type Subscriber = Rc<dyn Fn(&mut App)>;

/// Who is told when memory runs short.
#[derive(Default)]
struct Subscribers(Vec<Subscriber>);

impl Global for Subscribers {}

/// Calls `listener` on the UI thread each time the system runs short of memory.
pub(crate) fn subscribe(cx: &mut App, listener: impl Fn(&mut App) + 'static) {
    cx.default_global::<Subscribers>().0.push(Rc::new(listener));
}

/// Starts listening for the system's signal (once; later calls do nothing). Costs a thread that
/// sleeps until the signal comes.
pub(crate) fn watch(cx: &mut App) {
    if cx.has_global::<Watching>() {
        return;
    }
    cx.set_global(Watching);
    subscribe(cx, crate::droppable::drop_all);
    // One pending signal is as good as many: the subscribers run for all of them.
    let (tx, rx) = flume::bounded::<()>(1);
    arke_platform::memory::on_low_memory(move || {
        let _ = tx.try_send(());
    });
    cx.spawn(async move |cx| {
        while rx.recv_async().await.is_ok() {
            cx.update(run_subscribers);
        }
    })
    .detach();
}

/// Marks that [`watch`] has started.
struct Watching;

impl Global for Watching {}

/// Calls every subscriber, as a signal from the system does.
pub(crate) fn run_subscribers(cx: &mut App) {
    log::info!("the system is short of memory");
    let all: Vec<Subscriber> = cx
        .default_global::<Subscribers>()
        .0
        .iter()
        .map(Rc::clone)
        .collect();
    for subscriber in all {
        subscriber(cx);
    }
}
