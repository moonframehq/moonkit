use {
    super::support::boot,
    crate::{
        BootId,
        marker::{Found, Marker, State},
        reset::{Contents, Past, classify},
    },
    moonkit_lumen::durable::{Continuity, ResetGeneration},
};

const GENERATION: ResetGeneration = ResetGeneration::new(3);

fn marker(state: State, boot: Option<BootId>) -> Found {
    Found::Marker(Marker {
        state,
        boot,
        generation: GENERATION,
    })
}

#[test]
fn every_combination_of_database_marker_and_boot_is_classified() {
    let contents = [
        Contents::Absent,
        Contents::Empty,
        Contents::Session(ResetGeneration::new(2)),
        Contents::Session(GENERATION),
        Contents::Session(ResetGeneration::new(4)),
    ];
    let intact = Past::Session(Continuity::Intact);
    let missing = |marker| Past::Session(Continuity::MayHaveLostCommits { marker });
    let (held, lost) = (missing(Some(GENERATION)), Past::Lost {
        marker: Some(GENERATION),
    });
    let here = || Some(boot('a'));
    let elsewhere = || Some(boot('b'));
    let open = |boot| marker(State::Open, boot);
    let clean = |boot| marker(State::Clean, boot);

    let unmarked = [
        Past::New,
        Past::New,
        missing(None),
        missing(None),
        missing(None),
    ];
    let unreadable = [
        Past::Lost { marker: None },
        Past::Lost { marker: None },
        missing(None),
        missing(None),
        missing(None),
    ];
    let crashed = [lost, Past::New, held, intact, held];
    let reset = [lost, lost, held, held, held];
    let closed = [lost, lost, held, intact, held];

    for (found, now, expected) in [
        (Found::Missing, here(), unmarked),
        (Found::Missing, None, unmarked),
        (Found::Unreadable, here(), unreadable),
        (Found::Unreadable, None, unreadable),
        (open(here()), here(), crashed),
        (open(elsewhere()), here(), reset),
        (open(None), here(), reset),
        (open(here()), None, reset),
        // Two unknown boots are not the same boot.
        (open(None), None, reset),
        // Clean holds whatever the boot.
        (clean(here()), here(), closed),
        (clean(elsewhere()), here(), closed),
        (clean(None), here(), closed),
        (clean(here()), None, closed),
        (clean(None), None, closed),
    ] {
        for (contents, expected) in contents.into_iter().zip(expected) {
            assert_eq!(
                classify(contents, &found, now.as_ref()),
                expected,
                "{contents:?}, {found:?}, {now:?}"
            );
        }
    }
}

#[test]
fn a_marker_reads_back_only_if_every_part_is_understood() {
    let good = br#"{"version":1,"state":"open","boot":"aaaaaaaa","generation":3}"#;
    assert_eq!(Found::parse(good), marker(State::Open, Some(boot('a'))));
    let unknown = br#"{"version":1,"state":"clean","boot":null,"generation":3}"#;
    assert_eq!(Found::parse(unknown), marker(State::Clean, None));
    for bad in [
        &b""[..],
        b"{",
        b"clean",
        br#"{"version":2,"state":"clean","boot":null,"generation":3}"#,
        br#"{"version":1,"state":"shut","boot":null,"generation":3}"#,
        br#"{"version":1,"state":"clean","boot":"","generation":3}"#,
        br#"{"version":1,"state":"clean","boot":null,"generation":-1}"#,
        br#"{"version":1,"state":"clean","boot":null}"#,
        br#"{"version":1,"state":"clean","boot":null,"generation":3,"more":1}"#,
        br#"{"version":1,"state":"clean","boot":null,"generation":3}{"#,
    ] {
        assert_eq!(Found::parse(bad), Found::Unreadable);
    }
}

#[test]
fn boot_ids_that_could_repeat_are_refused() {
    for bad in ["", "-", "0000-0000", "not hex!", &"a".repeat(65)] {
        assert!(bad.parse::<BootId>().is_err(), "{bad}");
    }
    let upper: BootId = "ABCDEF01-2345".parse().unwrap();
    assert_eq!(upper, "abcdef01-2345".parse().unwrap());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn this_machines_boot_id_is_stable() {
    assert_eq!(BootId::current().unwrap(), BootId::current().unwrap());
}
