use proptest::prelude::*;
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::Rc};
use crate::web_app_lifecycle::{CreationGate, Lease, ProfileRetirement};
use crate::engine::web_app::WebAppEvents;
use crate::win32::panel_webapp::{retain_or_replace_view, ViewState};

#[derive(Clone, Debug)]
enum Op { Reserve(usize), Commit(usize), Fail(usize), Remove(usize), Close }

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0usize..2).prop_map(Op::Reserve),
        (0usize..16).prop_map(Op::Commit),
        (0usize..16).prop_map(Op::Fail),
        (0usize..2).prop_map(Op::Remove),
        Just(Op::Close),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    /// 8f86d3193 Fix sidebar creation generations: one in-flight creation per app key; only the lease
    /// that owns the current pending slot can commit or fail it. A lease that was removed, closed or
    /// replaced is dead and can never touch a replacement (model-checked over random op sequences).
    #[test]
    fn b_creation_gate_stale_lease_never_acts(ops in proptest::collection::vec(op(), 1..40)) {
        let keys = ["A", "B"];
        let mut gate = CreationGate::default();
        let mut leases: Vec<(usize, Lease)> = Vec::new();
        // model: per key, (index into leases, pending)
        let mut current: [Option<(usize, bool)>; 2] = [None, None];
        let mut closed = false;
        for op in ops {
            match op {
                Op::Reserve(k) => {
                    let got = gate.reserve(keys[k]);
                    if closed {
                        prop_assert!(got.is_err());
                    } else if current[k].is_some() {
                        prop_assert!(matches!(got, Ok(None)));
                    } else {
                        let lease = got.unwrap().expect("a free key reserves");
                        leases.push((k, lease));
                        current[k] = Some((leases.len() - 1, true));
                    }
                }
                Op::Commit(w) if !leases.is_empty() => {
                    let idx = w % leases.len();
                    let (lk, lease) = leases[idx].clone();
                    let expected = current[lk] == Some((idx, true));
                    prop_assert_eq!(gate.commit(keys[lk], &lease), expected);
                    if expected { current[lk] = Some((idx, false)); }
                }
                Op::Fail(w) if !leases.is_empty() => {
                    let idx = w % leases.len();
                    let (lk, lease) = leases[idx].clone();
                    let expected = current[lk] == Some((idx, true));
                    prop_assert_eq!(gate.fail(keys[lk], &lease), expected);
                    if expected { current[lk] = None; }
                }
                Op::Commit(_) | Op::Fail(_) => {}
                Op::Remove(k) => { gate.remove(keys[k]); current[k] = None; }
                Op::Close => { gate.close(); current = [None, None]; closed = true; }
            }
            for (idx, (lk, lease)) in leases.iter().enumerate() {
                let owns = matches!(current[*lk], Some((i, _)) if i == idx);
                prop_assert_eq!(lease.is_live(), owns);
                prop_assert_eq!(gate.pending(keys[*lk], lease), current[*lk] == Some((idx, true)));
            }
        }
    }

    /// 8f86d3193 Fix sidebar creation generations and native profile retirement: explicit erasure of
    /// the isolated profile is allowed only after every native browser process that served a request
    /// has exited AFTER its last dispatch; a later request on the same process re-arms the wait.
    #[test]
    fn b_profile_erase_waits_for_native_release(pid in 1u32..100_000, late_requests in 0usize..3, unknown in any::<bool>()) {
        let mut p = ProfileRetirement::default();
        let env = p.environment().unwrap();
        p.registration(env, true);
        // first request, then the browser pid is learned, then the request completes
        let r = p.request(Some(env)).unwrap();
        p.browser_pid(env, r, Some(pid));
        p.finish(r, true);
        p.released(env, Some(pid));
        // requests dispatched after that exit (same pid) make the earlier exit stale
        for _ in 0..late_requests {
            let r = p.request(Some(env)).unwrap();
            p.browser_pid(env, r, Some(pid));
            p.finish(r, true);
        }
        p.retire_environment(env);
        p.begin_clear();
        prop_assert_eq!(p.can_erase(), late_requests == 0, "an exit older than the last dispatch must not authorise erasure");
        if late_requests > 0 {
            p.released(env, Some(pid));
            prop_assert!(p.can_erase());
        }
        if unknown {
            p.uncertain();
            prop_assert!(!p.can_erase(), "an uncertain release never authorises erasure");
        }
    }

    /// 8f86d3193 Fix sidebar creation generations: UI events from a retired creation generation are
    /// dropped; events before retirement are delivered.
    #[test]
    fn b_retired_generation_delivers_no_title_events(before in 0usize..6, after in 0usize..6) {
        let mut gate = CreationGate::default();
        let lease = gate.reserve("A").unwrap().unwrap();
        let seen = Rc::new(Cell::new(0usize));
        let counter = seen.clone();
        let events = WebAppEvents {
            title_changed: Some(Rc::new(move |_id: &str, _title: String| counter.set(counter.get() + 1))),
            ..WebAppEvents::default()
        }.with_lease(lease);
        let deliver = events.title_changed.clone().unwrap();
        for _ in 0..before { deliver("A", "t".to_owned()); }
        gate.remove("A");
        for _ in 0..after { deliver("A", "t".to_owned()); }
        prop_assert_eq!(seen.get(), before);
    }

    /// b27123a7e Preserve unchanged sidebar app registrations across rail activation: registering the
    /// same app id with the same URL again (every rail click) returns the SAME live view with its page
    /// state, unread count and URL untouched and retires nothing. A changed URL or a removed view gets
    /// a fresh Loading view and retires the old one.
    #[test]
    fn b_reregistering_unchanged_app_keeps_its_view(
        steps in proptest::collection::vec((1u32..3, 0usize..2, 0u8..3), 1..30)
    ) {
        const URLS: [&str; 2] = ["https://a.example/", "https://b.example/"];
        let mut views = HashMap::new();
        for (id, u, action) in steps {
            let url = URLS[u];
            let prev = views.get(&id).cloned();
            let snapshot = prev.as_ref().map(|p: &Rc<RefCell<crate::win32::panel_webapp::AppView>>| {
                let v = p.borrow();
                (v.current_url.clone(), v.unread, v.last_reload, v.state.clone())
            });
            let reg = retain_or_replace_view(&mut views, id, url);
            match (&prev, snapshot) {
                (Some(p), Some((cur, unread, stamp, state)))
                    if p.borrow().initial_url == url && state != ViewState::Removed => {
                    prop_assert!(Rc::ptr_eq(&reg.view, p));
                    prop_assert!(reg.retired.is_none());
                    let v = reg.view.borrow();
                    prop_assert_eq!((v.current_url.clone(), v.unread, v.last_reload, v.state.clone()), (cur, unread, stamp, state));
                }
                (Some(p), _) => {
                    prop_assert!(!Rc::ptr_eq(&reg.view, p));
                    prop_assert!(Rc::ptr_eq(reg.retired.as_ref().unwrap(), p));
                    prop_assert_eq!(reg.view.borrow().state.clone(), ViewState::Loading);
                }
                (None, _) => {
                    prop_assert!(reg.retired.is_none());
                    prop_assert_eq!(reg.view.borrow().state.clone(), ViewState::Loading);
                }
            }
            match action {
                1 => {
                    let mut v = reg.view.borrow_mut();
                    v.state = ViewState::Ready;
                    v.unread += 1;
                    v.current_url = format!("{url}page");
                }
                2 => { reg.view.borrow_mut().state = ViewState::Removed; }
                _ => {}
            }
        }
    }
}
