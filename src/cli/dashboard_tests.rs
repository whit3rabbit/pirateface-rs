use super::*;

#[test]
fn resize_preserves_data_and_never_prints_remote_controls() {
    let mut m = Transfer {
        name: "org/model\n\x1b[2J".into(),
        bytes: 100,
        files: 3,
        ..Transfer::default()
    };
    for width in [80, 68, 67, 40, 20, 120] {
        m.update(Box::new(WindowSizeMsg { width, height: 24 }));
        let view = m.view();
        assert!(!view.contains('\x1b'));
        assert!(view.lines().all(|s| s.chars().count() < width as usize));
        assert_eq!(view.contains("(o o)"), width >= 68);
        assert_eq!(view.contains("unofficial"), width >= 31);
    }
    m.color = true;
    assert!(m.view().contains(GOLD));
    let escapes = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    let cells = escapes.replace_all(LOGO, "");
    // The colored face uses two vertical pixels per cell. Keep the data column aligned.
    assert!(ASCII.is_ascii());
    assert_eq!(
        cells
            .lines()
            .map(|line| line.chars().count())
            .collect::<Vec<_>>(),
        ASCII.lines().map(str::len).collect::<Vec<_>>()
    );
}

#[test]
fn retry_removes_partial_counts_and_does_not_double_count_completed_files() {
    let mut m = Transfer {
        width: 80,
        height: 24,
        bytes: 100,
        files: 2,
        ..Transfer::default()
    };
    let path = "a".to_owned();
    let mut send = |event: Event| {
        m.update(Box::new(event));
        m.view()
    };
    send(Event::FileDone {
        path: "cached".into(),
        source: Source::Cached,
        size: 20,
    });
    send(Event::FileStart {
        path: path.clone(),
        source: Source::Swarm,
        size: Some(80),
    });
    let progress = Event::Progress {
        path: path.clone(),
        done: 30,
        size: Some(80),
    };
    assert!(send(progress.clone()).contains("50%"));
    assert!(
        send(Event::Fallback {
            path: path.clone(),
            from: Source::Swarm,
            reason: "offline".into()
        })
        .contains("20%")
    );
    assert!(send(progress).contains("20%"));
    send(Event::FileStart {
        path: path.clone(),
        source: Source::HuggingFace,
        size: Some(80),
    });
    let done = send(Event::FileDone {
        path,
        source: Source::HuggingFace,
        size: 80,
    });
    assert!(done.contains("100%") && done.contains("2 / 2 files"));
}

#[test]
fn magnet_has_one_transfer_for_many_files() {
    let mut m = Transfer {
        width: 80,
        height: 24,
        magnet: true,
        files: 12,
        ..Transfer::default()
    };
    m.update(Box::new(Event::FileStart {
        path: "torrent".into(),
        source: Source::Swarm,
        size: None,
    }));
    let view = m.view();
    assert!(view.contains("Info hash") && view.contains("12 files"));
    assert!(view.contains("Total size unknown"));
    assert!(!view.contains("0 / 12"));
}
