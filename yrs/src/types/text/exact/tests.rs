use super::{BulkInsertError, BulkInsertWork, ExactContent, ExactRun};
use crate::block::ItemContent;
use crate::types::{
    text::{Diff, YChange},
    Attrs,
};
use crate::updates::decoder::Decode;
use crate::{
    Any, ClientID, Doc, GetString, OffsetKind, Options, Out, ReadTxn, StateVector, Text, TextRef,
    Transact, Update,
};

fn doc(id: u64) -> (Doc, TextRef) {
    let mut options = Options::with_client_id(ClientID::new(id));
    options.offset_kind = OffsetKind::Utf16;
    options.cleanup_formatting = false;
    let doc = Doc::with_options(options);
    let text = doc.get_or_insert_text("text");
    (doc, text)
}
fn attrs(keys: &[&str]) -> Attrs {
    keys.iter()
        .map(|k| ((*k).into(), Any::Bool(true)))
        .collect()
}
fn run(s: &str, keys: &[&str]) -> ExactRun {
    ExactRun {
        content: ExactContent::Text(s.into()),
        attributes: attrs(keys),
    }
}
fn state(doc: &Doc) -> Vec<u8> {
    doc.transact()
        .encode_state_as_update_v1(&StateVector::default())
}
fn load(bytes: &[u8], id: u64) -> (Doc, TextRef) {
    let (d, t) = doc(id);
    d.transact_mut()
        .apply_update(Update::decode_v1(bytes).unwrap())
        .unwrap();
    (d, t)
}
fn apply(d: &Doc, bytes: &[u8]) {
    d.transact_mut()
        .apply_update(Update::decode_v1(bytes).unwrap())
        .unwrap();
}
fn seed(runs: &[ExactRun]) -> Vec<u8> {
    let (d, t) = doc(1);
    let mut at = 0;
    for run in runs {
        if let ExactContent::Text(s) = &run.content {
            t.insert_with_attributes(&mut d.transact_mut(), at, s, run.attributes.clone());
            at += s.encode_utf16().count() as u32;
        }
    }
    state(&d)
}

#[test]
fn boundary_closes_without_crossing_or_deleting_original_format() {
    for local_id in [2, 99] {
        let bytes = seed(&[run("a", &[]), run("b", &["bold"])]);
        let (local, t) = load(&bytes, local_id);
        let (remote, r) = load(&bytes, 50);
        let before = local.transact().state_vector();
        {
            let mut txn = local.transact_mut();
            let work = t
                .insert_runs_exact(&mut txn, 1, [run("xy", &["bold"])])
                .unwrap();
            assert_eq!(
                work,
                BulkInsertWork {
                    position_walks: 1,
                    content_items: 1,
                    interior_format_items: 0,
                    boundary_format_items: 2,
                    boundary_keys: 1
                }
            );
            assert!(txn.delete_set().is_empty());
            let mut ptr = t.0.start;
            let mut chain = Vec::new();
            while let Some(item) = ptr {
                if item.id.client.get() == local_id {
                    chain.push(item);
                }
                ptr = item.right;
            }
            assert_eq!(chain.len(), 3);
            for pair in chain.windows(2) {
                assert_eq!(pair[1].origin, Some(pair[0].last_id()));
            }
            assert!(
                matches!(&chain[2].content,ItemContent::Format(k,v) if k.as_ref()=="bold" && v.as_ref()==&Any::Null)
            );
            assert!(
                matches!(&chain[2].right.unwrap().content,ItemContent::Format(k,v) if k.as_ref()=="bold" && v.as_ref()==&Any::Bool(true))
            );
            assert_eq!(chain[2].right.unwrap().id.client.get(), 1);
        }
        r.insert_with_attributes(&mut remote.transact_mut(), 1, "R", Attrs::new());
        let a = local.transact().encode_state_as_update_v1(&before);
        let b = remote.transact().encode_state_as_update_v1(&before);
        apply(&local, &b);
        apply(&remote, &a);
        assert_eq!(state(&local), state(&remote));
        let diffs = t.diff(&local.transact(), YChange::identity);
        assert!(t.get_string(&local.transact()).contains("xy"));
        for diff in diffs {
            if matches!(&diff.insert,Out::Any(Any::String(s)) if s.contains('R')) {
                assert_eq!(diff.attributes, None);
            }
        }
    }
}

#[test]
fn two_runs_stay_contiguous_at_bold_italic_boundary() {
    for local_id in [2, 99] {
        let bytes = seed(&[run("a", &["bold", "italic"]), run("b", &["bold", "italic"])]);
        let (local, t) = load(&bytes, local_id);
        let (remote, r) = load(&bytes, 50);
        let sv = local.transact().state_vector();
        t.insert_runs_exact(
            &mut local.transact_mut(),
            1,
            [run("x", &["bold"]), run("y", &[])],
        )
        .unwrap();
        r.insert_with_attributes(&mut remote.transact_mut(), 1, "R", Attrs::new());
        let a = local.transact().encode_state_as_update_v1(&sv);
        let b = remote.transact().encode_state_as_update_v1(&sv);
        apply(&local, &b);
        apply(&remote, &a);
        assert_eq!(state(&local), state(&remote));
        assert!(t.get_string(&local.transact()).contains("xy"));
    }
}

#[test]
fn shares_formats_and_counts_only_changed_keys() {
    let (d, t) = doc(7);
    let mut txn = d.transact_mut();
    let work = t
        .insert_runs_exact(
            &mut txn,
            0,
            [
                run("a", &["bold", "italic"]),
                run("b", &["bold", "link"]),
                run("c", &["bold", "link"]),
            ],
        )
        .unwrap();
    assert_eq!(
        work,
        BulkInsertWork {
            position_walks: 1,
            content_items: 3,
            interior_format_items: 2,
            boundary_format_items: 4,
            boundary_keys: 3
        }
    );
    assert!(txn.delete_set().is_empty());
    assert_eq!(
        t.diff(&txn, YChange::identity),
        vec![
            Diff::new("a".into(), Some(Box::new(attrs(&["bold", "italic"])))),
            Diff::new("bc".into(), Some(Box::new(attrs(&["bold", "link"]))))
        ]
    );
}

#[test]
fn empty_runs_bounds_embeds_and_all_edges() {
    for at in [0, 1, 2] {
        let bytes = seed(&[run("a", &["bold"]), run("b", &["italic"])]);
        let (d, t) = load(&bytes, 7);
        let mut txn = d.transact_mut();
        let initial = txn.state_vector();
        assert_eq!(
            t.insert_runs_exact(&mut txn, 3, [run("x", &[])]),
            Err(BulkInsertError::IndexOutOfBounds { index: 3, len: 2 })
        );
        assert_eq!(
            t.insert_runs_exact(&mut txn, at, [run("", &["x"])])
                .unwrap(),
            BulkInsertWork::default()
        );
        assert_eq!(initial, txn.state_vector());
        let work = t
            .insert_runs_exact(
                &mut txn,
                at,
                [
                    run("", &["ignored"]),
                    ExactRun {
                        content: ExactContent::Embed(Any::from(42)),
                        attributes: attrs(&["foreign"]),
                    },
                    run("中👩‍💻", &[]),
                ],
            )
            .unwrap();
        assert_eq!(work.content_items, 2);
        assert_eq!(work.position_walks, 1);
        assert!(txn.delete_set().is_empty());
        assert!(work.boundary_format_items <= 2 * work.boundary_keys);
        assert!(t
            .diff(&txn, YChange::identity)
            .iter()
            .any(|d| d.insert == Out::Any(Any::from(42))
                && d.attributes.as_deref() == Some(&attrs(&["foreign"]))));
    }
}

#[test]
fn allocation_does_not_depend_on_map_order() {
    let mut expected = None;
    for order in [
        ["b", "i", "code", "link"],
        ["link", "code", "i", "b"],
        ["i", "b", "link", "code"],
    ] {
        let (d, t) = doc(7);
        t.insert_runs_exact(
            &mut d.transact_mut(),
            0,
            [run("abc", &order), run("x", &[]), run("z", &order)],
        )
        .unwrap();
        let bytes = state(&d);
        if let Some(ref expected) = expected {
            assert_eq!(&bytes, expected);
        } else {
            expected = Some(bytes);
        }
    }
}

#[test]
fn exact_null_unknown_keys_and_closure_preserve_neighbours() {
    let base = seed(&[run("ab", &["foreign", "bold"]), run("cd", &["italic"])]);
    for at in 0..=4 {
        let (d, t) = load(&base, 7);
        let before = t.diff(&d.transact(), YChange::identity);
        let mut attributes = attrs(&["novel"]);
        attributes.insert("bold".into(), Any::Null);
        {
            let mut txn = d.transact_mut();
            let work = t
                .insert_runs_exact(
                    &mut txn,
                    at,
                    [ExactRun {
                        content: ExactContent::Text("X".into()),
                        attributes,
                    }],
                )
                .unwrap();
            assert!(txn.delete_set().is_empty());
            assert!(work.boundary_format_items <= 2 * work.boundary_keys);
            let diff = t.diff(&txn, YChange::identity);
            assert!(diff.iter().any(|d| d.insert == Out::Any(Any::from("X"))
                && d.attributes.as_deref() == Some(&attrs(&["novel"]))));
        }
        t.remove_range(&mut d.transact_mut(), at, 1);
        assert_eq!(t.diff(&d.transact(), YChange::identity), before);
    }
}

#[test]
fn closed_chain_is_one_undo_step() {
    let (d, t) = doc(7);
    t.insert_with_attributes(&mut d.transact_mut(), 0, "ab", attrs(&["bold", "italic"]));
    let before = t.diff(&d.transact(), YChange::identity);
    let mut undo = crate::UndoManager::new();
    undo.expand_scope(&d, &t);
    t.insert_runs_exact(
        &mut d.transact_mut(),
        1,
        [run("x", &["bold"]), run("y", &[])],
    )
    .unwrap();
    let after = t.diff(&d.transact(), YChange::identity);
    assert!(undo.undo_blocking());
    assert!(!undo.can_undo());
    assert_eq!(t.diff(&d.transact(), YChange::identity), before);
    assert!(undo.redo_blocking());
    assert!(!undo.can_redo());
    assert_eq!(t.diff(&d.transact(), YChange::identity), after);
}
