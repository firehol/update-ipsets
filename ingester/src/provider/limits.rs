use super::{
    records::{self, Order, Records},
    tests::Fixture,
    *,
};
use iprange_livedb::CancellationToken;

#[test]
fn sort_cancellation_and_spill_bounds() {
    let dir = Fixture::new();
    let token = CancellationToken::new();
    let mut rows = Records::create_with_cancel(&dir.0, &token).unwrap();
    let id = rows.label(Label::Asn(42, String::new())).unwrap();
    rows.emit(Family::Ipv4, 0, u32::MAX as u128, id, 0).unwrap();
    token.cancel();
    let e = records::sort(&mut rows, &dir.0, Order::Address).unwrap_err();
    assert!(e.to_string().contains("cancelled"));
    assert!(crate::extract::input_failure(&e).is_none());
    let dir = Fixture::new();
    let mut rows = Records::create(&dir.0).unwrap();
    let id = rows.label(Label::Country("US".into())).unwrap();
    rows.bytes_left.set(56);
    rows.emit(Family::Ipv4, 1, 2, id, 0).unwrap();
    let e = rows.emit(Family::Ipv4, 3, 4, id, 0).unwrap_err();
    assert_eq!(
        crate::extract::input_failure(&e),
        Some("provider temporary-data limit")
    );
}

#[test]
fn location_and_output_labels_share_dictionary_budget() {
    let dir = Fixture::new();
    let mut rows = Records::create(&dir.0).unwrap();
    rows.dictionary_charge(64 * 1024 * 1024 - 520).unwrap();
    let label = Label::Country("US".into());
    let id = rows.label(label.clone()).unwrap();
    assert_eq!(rows.label(label).unwrap(), id);
    assert!(rows.label(Label::Country("CA".into())).is_err());
}

#[test]
#[ignore = "requires downloaded provider components"]
fn public_components() {
    use std::{env, path::Path};
    let format = env::var("INGESTER_PROVIDER_FORMAT").unwrap();
    let samples = env::var("INGESTER_PROVIDER_SAMPLES").unwrap();
    let catalog = crate::catalog::load(Path::new("../configs/firehol")).unwrap();
    let (name, source) = catalog
        .sources
        .iter()
        .find(|(_, source)| {
            source
                .provider_inputs
                .first()
                .is_some_and(|input| input.format == format)
        })
        .unwrap();
    let paths = source
        .provider_inputs
        .iter()
        .map(|input| {
            let family = match input.family {
                Family::Ipv4 => "ipv4",
                Family::Ipv6 => "ipv6",
                Family::Both => "both",
            };
            Path::new(&samples).join(format!("{format}-{family}"))
        })
        .collect::<Vec<_>>();
    let dir = Fixture::new();
    let mut root = crate::layout::Root::open(&dir.0).unwrap();
    assert!(matches!(
        import_files(&mut root, *name, source, &paths).unwrap(),
        Outcome::Applied(_)
    ));
    let reader = open(&root, *name).unwrap().unwrap();
    for (family, db) in [(Family::Ipv4, reader.ipv4), (Family::Ipv6, reader.ipv6)] {
        let expected = source
            .provider_inputs
            .iter()
            .any(|i| i.family == family || i.family == Family::Both);
        assert_eq!(db.is_some(), expected);
        if let Some(db) = db {
            let metadata: Metadata =
                serde_json::from_slice(&db.metadata_json().unwrap().unwrap()).unwrap();
            assert!(!metadata.labels.is_empty());
            let ranges = db.info().range_record_count;
            assert!(
                ranges > 0,
                "public {format} sample has no {family:?} ranges"
            );
            eprintln!(
                "{format} {family:?} ranges {ranges}, dictionary entries {}",
                metadata.labels.len()
            );
        }
    }
}

#[test]
fn abandoned_private_reservation_does_not_block_replay() {
    let dir = Fixture::new();
    let path = dir
        .0
        .join(format!(".iprange-reservation-{}.tmp", "07".repeat(16)));
    std::fs::write(&path, b"incomplete").unwrap();
    let unrelated = dir.0.join("keep.tmp");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    for _ in 0..2 {
        crate::store::sdk::recover_provider_generation(&dir.0, true, true).unwrap();
    }
    assert!(!path.exists());
    assert!(unrelated.exists());
}
