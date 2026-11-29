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
            interior_format_items: 1,
            boundary_format_items: 5,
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

/// Counts encoded item fields directly. There is no hidden wire envelope: every
/// byte is content, origins, or the ordinary info/parent fields. Boundary work is
/// counted by the primitive and bounded independently of the number of runs.
#[test]
fn random_shared_formats_have_no_per_run_item_tax() {
    use crate::updates::encoder::{Encoder, EncoderV1};
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }
    fn items(t: &TextRef) -> (u64, usize, usize, usize) {
        let (mut n, mut all, mut content, mut ids) = (0, 0, 0, 0);
        let mut ptr = t.0.start;
        while let Some(p) = ptr {
            if p.id.client.get() == 7 {
                assert!(!p.is_deleted());
                n += 1;
                let mut e = EncoderV1::new();
                p.encode(&mut e);
                all += e.to_vec().len();
                let mut e = EncoderV1::new();
                p.content.encode(&mut e);
                content += e.to_vec().len();
                let mut e = EncoderV1::new();
                if let Some(id) = p.origin {
                    e.write_left_id(&id);
                }
                if let Some(id) = p.right_origin {
                    e.write_right_id(&id);
                }
                ids += e.to_vec().len();
            }
            ptr = p.right;
        }
        (n, all, content, ids)
    }
    for seed in 1..=300 {
        let mut random = seed;
        let base = super::tests::seed(&[run("a", &[]), run("b", &["bold", "italic"])]);
        let (old, o) = load(&base, 7);
        let (new, n) = load(&base, 7);
        let runs: Vec<_> = (0..24)
            .map(|_| {
                let bits = next(&mut random);
                let keys: Vec<_> = ["bold", "italic", "code", "link"]
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(i, _)| bits & (1 << i) != 0)
                    .map(|(_, k)| k)
                    .collect();
                run("x", &keys)
            })
            .collect();
        {
            let mut txn = old.transact_mut();
            for (i, r) in runs.iter().enumerate() {
                o.insert_with_attributes(&mut txn, 1 + i as u32, "x", r.attributes.clone());
            }
        }
        let work = {
            let mut txn = new.transact_mut();
            let w = n.insert_runs_exact(&mut txn, 1, runs).unwrap();
            assert!(txn.delete_set().is_empty());
            w
        };
        let a = items(&o);
        let b = items(&n);
        assert!(
            b.0 <= a.0 + work.boundary_format_items,
            "seed {}: {:?} {:?} {:?}",
            seed,
            a,
            b,
            work
        );
        assert!(work.boundary_format_items <= 2 * work.boundary_keys);
        // Every item in this fixture inherits a parent via an origin: one info
        // byte per item, then exactly its origins and content, no other bytes.
        assert_eq!(a.1, a.0 as usize + a.2 + a.3);
        assert_eq!(b.1, b.0 as usize + b.2 + b.3);
        // Optional right origins occupy existing Item fields, not heap nodes.
        assert!(b.3 <= b.0 as usize * 30); // two IDs, each at most u64+u32 varints
    }
}

#[test]
fn deleted_plain_gap_keeps_before_anchor_before_later_insertion() {
    use crate::{Assoc, IndexedSequence};
    let (d, t) = doc(7);
    t.insert(&mut d.transact_mut(), 0, "abCD");
    let a = t
        .sticky_index(&mut d.transact_mut(), 2, Assoc::Before)
        .unwrap();
    t.remove_range(&mut d.transact_mut(), 0, 2);
    t.insert_runs_exact(&mut d.transact_mut(), 0, [run("xy", &[])])
        .unwrap();
    assert_eq!(a.get_offset(&d.transact()).unwrap().index, 0);
}

/// PerRun writes x, then crosses ORIGINAL bold/italic on-formats to write y:
/// a x ORIGINAL_B+ ORIGINAL_I+ y b. Closed insertion must instead write
/// a x OWN_B+ OWN_I+ y OWN_B- OWN_I- ORIGINAL_B+ ORIGINAL_I+ b.
/// Four extra items protect two keys; neither original boundary is consumed.
#[test]
fn plain_then_marked_bulk_pays_two_boundary_items_per_original_key() {
    let base = seed(&[run("a", &[]), run("b", &["bold", "italic"])]);
    let (old, o) = load(&base, 7);
    let (new, n) = load(&base, 7);
    {
        let mut txn = old.transact_mut();
        o.insert_with_attributes(&mut txn, 1, "x", Attrs::new());
        o.insert_with_attributes(&mut txn, 2, "y", attrs(&["bold", "italic"]));
    }
    let work = n
        .insert_runs_exact(
            &mut new.transact_mut(),
            1,
            [run("x", &[]), run("y", &["bold", "italic"])],
        )
        .unwrap();
    let count = |t: &TextRef| {
        let mut p = t.0.start;
        let mut n = 0;
        while let Some(i) = p {
            n += u64::from(i.id.client.get() == 7);
            p = i.right;
        }
        n
    };
    assert_eq!(count(&o), 2);
    assert_eq!(count(&n), 6);
    assert_eq!(work.boundary_format_items, 4);
    assert_eq!(work.boundary_keys, 2);
    assert_eq!(work.interior_format_items, 0);
}

#[test]
fn plain_context_random_shapes_have_no_boundary_allowance() {
    fn next(s: &mut u64) -> u64 {
        *s ^= *s << 13;
        *s ^= *s >> 7;
        *s ^= *s << 17;
        *s
    }
    let count = |t: &TextRef| {
        let mut p = t.0.start;
        let mut n = 0;
        while let Some(i) = p {
            n += u64::from(i.id.client.get() == 7);
            p = i.right;
        }
        n
    };
    for seed in 1..=300 {
        let base = super::tests::seed(&[run("ab", &[])]);
        let (old, o) = load(&base, 7);
        let (new, n) = load(&base, 7);
        let mut random = seed;
        let mut runs = Vec::new();
        for _ in 0..12 {
            let bits = next(&mut random);
            let keys: Vec<_> = ["bold", "italic", "code", "link"]
                .iter()
                .copied()
                .enumerate()
                .filter(|(i, _)| bits & (1 << i) != 0)
                .map(|(_, k)| k)
                .collect();
            let r = run("x", &keys);
            // Compare the SAME normalized runs, avoiding the separate win from
            // joining adjacent equal-attribute input text before native calls.
            if runs
                .last()
                .is_some_and(|last: &ExactRun| last.attributes == r.attributes)
            {
                continue;
            }
            runs.push(r);
        }
        {
            let mut txn = old.transact_mut();
            for (i, r) in runs.iter().enumerate() {
                o.insert_with_attributes(&mut txn, 1 + i as u32, "x", r.attributes.clone());
            }
        }
        n.insert_runs_exact(&mut new.transact_mut(), 1, runs.clone())
            .unwrap();
        assert!(
            count(&n) <= count(&o),
            "seed {}: old={} new={}",
            seed,
            count(&o),
            count(&n)
        );
    }
}

/// PerRun does not always keep shared formats open: for overlapping sets it
/// emits redundant negations/restorations around the second run. A closed cursor
/// need not reproduce that tax. Both paths have exactly the same visible marks.
#[test]
fn shared_code_overlapping_sets_reduce_twelve_items_to_eight() {
    let base = seed(&[run("ab", &[])]);
    let (old, o) = load(&base, 7);
    let (new, n) = load(&base, 7);
    {
        let mut txn = old.transact_mut();
        o.insert_with_attributes(&mut txn, 1, "x", attrs(&["code", "italic", "link"]));
        o.insert_with_attributes(&mut txn, 2, "y", attrs(&["code"]));
    }
    n.insert_runs_exact(
        &mut new.transact_mut(),
        1,
        [run("x", &["code", "italic", "link"]), run("y", &["code"])],
    )
    .unwrap();
    let count = |t: &TextRef| {
        let mut p = t.0.start;
        let mut n = 0;
        while let Some(i) = p {
            n += u64::from(i.id.client.get() == 7);
            p = i.right;
        }
        n
    };
    assert_eq!(count(&o), 12);
    assert_eq!(count(&n), 8);
    assert_eq!(
        o.diff(&old.transact(), YChange::identity),
        n.diff(&new.transact(), YChange::identity)
    );
}

/// Equal item counts must not retain a second Arc allocation for each closing
/// key. The cursor reuses the emitted key after forward() updates attributes.
#[test]
fn closing_format_shares_its_opening_key_allocation() {
    let (d, t) = doc(7);
    t.insert_runs_exact(
        &mut d.transact_mut(),
        0,
        [run("x", &["bold"]), run("y", &[])],
    )
    .unwrap();
    let mut keys = Vec::new();
    let mut ptr = t.0.start;
    while let Some(item) = ptr {
        if let ItemContent::Format(key, _) = &item.content {
            keys.push(key.clone());
        }
        ptr = item.right;
    }
    assert_eq!(keys.len(), 2);
    assert!(std::sync::Arc::ptr_eq(&keys[0], &keys[1]));
}
