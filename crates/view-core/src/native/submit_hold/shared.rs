//! Whether an invocation nvim sent is this view's own, on a server several
//! views share.
//!
//! nvim cannot tell which UI typed a key, so a view key or a `:View` line
//! on a shared server is sent to every view attached. Each view acts on
//! the ones that follow a key it forwarded, and a view alone on its server
//! acts on every one, whatever the timing.

use std::time::Duration;

use crate::model::Model;
use crate::native::speculate::SpecStamp;

/// How long after view forwarded a key an invocation from a shared server
/// is read as that key's. Well above a local engine's round trip on a
/// loaded host, which the live tests bound at half a second, and short
/// enough that a key typed in another view a moment later is not read as
/// this view's. A shared server is always local.
pub const OWN_INVOCATION_WINDOW: Duration = Duration::from_millis(500);

/// Whether an invocation arriving at the moment `now` reads is this view's
/// to act on: always where no other view shares the server, and otherwise
/// where view forwarded a key within [`OWN_INVOCATION_WINDOW`] before it,
/// widened by `'timeoutlen'`, which nvim waits out before it runs a mapping
/// whose keys begin a longer one. `now` is called only on a shared server.
#[must_use]
pub fn owns_invocation(model: &Model, now: impl FnOnce() -> SpecStamp) -> bool {
    let hold = &model.submit_hold;
    let window = OWN_INVOCATION_WINDOW + hold.timeoutlen.unwrap_or(Duration::ZERO);
    model.engine.views_attached <= 1
        || hold
            .last_key
            .is_some_and(|sent| now().age_since(sent) <= window)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(millis: u64) -> SpecStamp {
        SpecStamp::new(Duration::from_millis(millis))
    }

    /// A model that forwarded its newest key at `sent` milliseconds, on a
    /// server `views` views share.
    fn model(views: u64, sent: Option<u64>) -> Model {
        let mut model = Model::new();
        model.engine.views_attached = views;
        if let Some(sent) = sent {
            model.submit_hold.note_key_sent(at(sent), None, true);
        }
        model
    }

    #[test]
    fn a_view_alone_on_its_server_owns_every_invocation_whatever_the_timing() {
        for views in [0, 1] {
            assert!(owns_invocation(&model(views, None), || at(0)));
            assert!(owns_invocation(&model(views, Some(0)), || at(3_600_000)));
        }
        let read = std::cell::Cell::new(false);
        let alone = owns_invocation(&model(1, Some(0)), || {
            read.set(true);
            at(0)
        });
        assert!(alone && !read.get(), "a view alone reads no clock");
    }

    #[test]
    fn a_shared_view_owns_an_invocation_inside_the_window_after_its_key() {
        let model = model(2, Some(1000));
        let edge = Duration::from_millis(1000) + OWN_INVOCATION_WINDOW;
        assert!(owns_invocation(&model, || at(1000)));
        assert!(owns_invocation(&model, || SpecStamp::new(edge)));
        let late = SpecStamp::new(edge + Duration::from_millis(1));
        assert!(!owns_invocation(&model, || late));
    }

    #[test]
    fn a_shared_view_that_forwarded_no_key_owns_no_invocation() {
        assert!(!owns_invocation(&model(2, None), || at(0)));
    }

    #[test]
    fn the_window_waits_out_the_timeoutlen_of_a_mapping_that_begins_a_longer_one() {
        let mut model = model(3, Some(0));
        model
            .submit_hold
            .learn_user_keys(&[], Some(Duration::from_millis(1000)));
        let edge = Duration::from_millis(1000) + OWN_INVOCATION_WINDOW;
        assert!(owns_invocation(&model, || SpecStamp::new(edge)));
        let late = SpecStamp::new(edge + Duration::from_millis(1));
        assert!(!owns_invocation(&model, || late));
    }

    /// A replacement engine no other view shares sends no report, so the
    /// count the replaced one left is forgotten with it.
    #[test]
    fn a_replaced_engine_is_read_as_one_no_other_view_shares() {
        let mut model = model(2, None);
        model.engine.forget_overlays();
        assert!(owns_invocation(&model, || at(0)));
    }

    #[test]
    fn the_servers_report_sets_how_many_views_share_it() {
        let mut model = model(0, None);
        let _ = crate::update::update(&mut model, crate::msg::Msg::ViewsAttached { count: 2 });
        assert!(!owns_invocation(&model, || at(0)));
    }
}
