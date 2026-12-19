use super::*;
use proptest::prelude::*;
use std::collections::BTreeMap;

const HEADER: &str = "# pack-refs with: peeled fully-peeled sorted \n";

/// One ref of the model: its oid as the file holds it, and the peeled
/// id of an annotated tag.
#[derive(Debug, Clone)]
struct Packed {
    oid: String,
    peeled: Option<String>,
}

/// A lowercase SHA-1 id, a SHA-256 id, or an uppercase SHA-1 id. Only
/// the first one is an answer. The others make the reader decline.
fn oid() -> impl Strategy<Value = String> {
    prop_oneof![
        6 => "[0-9a-f]{40}",
        1 => "[0-9a-f]{64}",
        1 => "[0-9A-F]{40}",
    ]
}

/// Short names over a small alphabet, so one name is often a prefix
/// of another one.
fn name() -> impl Strategy<Value = String> {
    (
        prop::sample::select(vec!["refs/heads/", "refs/tags/", "refs/remotes/origin/"]),
        "[ab][ab-]{0,3}",
    )
        .prop_map(|(dir, leaf)| format!("{dir}{leaf}"))
}

fn refs() -> impl Strategy<Value = BTreeMap<String, Packed>> {
    let packed =
        (oid(), prop::option::of("[0-9a-f]{40}")).prop_map(|(oid, peeled)| Packed { oid, peeled });
    prop::collection::btree_map(name(), packed, 0..10)
}

/// The file as git writes it: a header, then the refs in name order,
/// each with a `^` line after it when it peels.
fn render(refs: &BTreeMap<String, Packed>, header: bool) -> String {
    let mut out = if header {
        HEADER.to_string()
    } else {
        String::new()
    };
    for (name, packed) in refs {
        out.push_str(&format!("{} {name}\n", packed.oid));
        if let Some(peeled) = &packed.peeled {
            out.push_str(&format!("^{peeled}\n"));
        }
    }
    out
}

/// The names to ask for: every ref, its extensions and its prefixes,
/// the peeled ids, the oids, and the header text.
fn probes(refs: &BTreeMap<String, Packed>) -> Vec<String> {
    let mut out = vec!["pack-refs with: peeled fully-peeled sorted ".to_string()];
    for (name, packed) in refs {
        out.push(name.clone());
        out.push(format!("{name}x"));
        out.push(format!("{name}/x"));
        out.push(name[..name.len() - 1].to_string());
        out.extend(packed.peeled.iter().map(|p| format!("^{p}")));
        out.push(packed.oid.clone());
    }
    out
}

/// A full SHA-1 id in lowercase hex, written apart from `sha1_hex`.
fn is_sha1(oid: &str) -> bool {
    oid.len() == 40 && oid.chars().all(|c| "0123456789abcdef".contains(c))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A lookup gives the oid of the ref with exactly that name, when
    /// it is a lowercase SHA-1 id. Every other name gives `None`.
    #[test]
    fn prop_packed_lookup_finds_exactly_the_named_ref(refs in refs(), header in any::<bool>()) {
        let text = render(&refs, header);
        for probe in probes(&refs) {
            let want = refs.get(&probe).map(|p| p.oid.clone()).filter(|oid| is_sha1(oid));
            prop_assert_eq!(packed_ref_lookup(&text, &probe), want, "{}", probe);
        }
    }
}
