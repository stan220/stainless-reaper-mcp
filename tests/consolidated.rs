use serde_json::{Value, json};
use stainless_reaper_mcp::consolidated::*;

#[test]
fn track_read_maps_actions_and_validates_index() {
    let p = |action, ti| TrackReadParams {
        action,
        track_index: ti,
        track_guid: None,
        track_name: None,
        compact: false,
    };
    assert_eq!(
        plan_track_read(&p(TrackReadAction::List, None))
            .unwrap()
            .command,
        "track.get_all"
    );
    let g = plan_track_read(&p(TrackReadAction::Get, Some(2))).unwrap();
    assert_eq!(g.command, "track.get_info");
    assert_eq!(g.args, json!({"track_index": 2}));
    assert!(g.read_only);
    assert!(plan_track_read(&p(TrackReadAction::Get, None)).is_err());
    assert!(plan_track_read(&p(TrackReadAction::Peak, None)).is_err());
    assert_eq!(
        plan_track_read(&p(TrackReadAction::Peak, Some(-1)))
            .unwrap()
            .args,
        json!({"track_index": -1})
    );
    assert!(plan_track_read(&p(TrackReadAction::Peak, Some(-2))).is_err());
    assert_eq!(
        plan_track_read(&p(TrackReadAction::MixerState, None))
            .unwrap()
            .command,
        "track.get_mixer_state"
    );
    assert_eq!(
        plan_track_read(&p(TrackReadAction::Instruments, None))
            .unwrap()
            .command,
        "track.get_instruments"
    );
}

fn tw(action: TrackWriteAction) -> TrackWriteParams {
    TrackWriteParams {
        action,
        track_index: Some(3),
        track_guid: None,
        track_name: None,
        volume_db: None,
        pan: None,
        mute: None,
        solo: None,
        arm: None,
        r: None,
        g: None,
        b: None,
        input_index: None,
        folder_depth: None,
        mode: None,
        track_indices: None,
        show_in_arrange: None,
        show_in_mixer: None,
        height: None,
        invert: None,
        width: None,
        channels: None,
        monitor: None,
        device: None,
        channel: None,
        enabled: None,
        name: None,
        dry_run: None,
    }
}

#[test]
fn track_write_maps_all_sixteen_legacy_commands_and_undo_labels() {
    let mut p = tw(TrackWriteAction::Volume);
    p.volume_db = Some(-6.0);
    p.dry_run = Some(true);
    let plan = plan_track_write(&p).unwrap();
    assert_eq!(plan.command, "track.set_volume");
    assert_eq!(
        plan.args,
        json!({"track_index": 3, "volume_db": -6.0, "dry_run": true})
    );
    assert_eq!(plan.undo_label.as_deref(), Some("MCP: track_set_volume"));
    assert!(!plan.read_only);

    let mut p = tw(TrackWriteAction::Pan);
    p.pan = Some(0.5);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_pan");
    let mut p = tw(TrackWriteAction::Mute);
    p.mute = Some(true);
    assert_eq!(plan_track_write(&p).unwrap().args["mute"], true);
    let mut p = tw(TrackWriteAction::Solo);
    p.solo = Some(false);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_solo");
    let mut p = tw(TrackWriteAction::RecordArm);
    p.arm = Some(true);
    assert_eq!(plan_track_write(&p).unwrap().args["arm"], true);

    let mut p = tw(TrackWriteAction::Color);
    p.r = Some(1);
    p.g = Some(2);
    p.b = Some(3);
    assert_eq!(
        plan_track_write(&p).unwrap().args,
        json!({"track_index": 3, "r": 1, "g": 2, "b": 3})
    );
    p.r = Some(256);
    assert!(plan_track_write(&p).is_err());

    let mut p = tw(TrackWriteAction::Input);
    p.input_index = Some(4);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_input");
    let mut p = tw(TrackWriteAction::Folder);
    p.folder_depth = Some(1);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_folder");

    let mut p = tw(TrackWriteAction::AutomationMode);
    p.track_index = Some(-1);
    p.mode = Some(4);
    assert_eq!(
        plan_track_write(&p).unwrap().args,
        json!({"track_index": -1, "mode": 4})
    );
    p.mode = Some(7);
    assert!(plan_track_write(&p).is_err());

    let mut p = tw(TrackWriteAction::Display);
    p.track_indices = Some(vec![-1, 0]);
    p.height = Some(48);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_display");
    p.track_indices = Some(vec![]);
    assert!(plan_track_write(&p).is_err());
    p.track_indices = Some(vec![0]);
    p.height = None;
    assert!(plan_track_write(&p).is_err());
    p.show_in_mixer = Some(true);
    assert!(plan_track_write(&p).is_ok());

    let mut p = tw(TrackWriteAction::Phase);
    p.invert = Some(true);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_phase");
    let mut p = tw(TrackWriteAction::Width);
    p.track_index = Some(-1);
    p.width = Some(1.5);
    assert_eq!(plan_track_write(&p).unwrap().command, "track.set_width");
    let mut p = tw(TrackWriteAction::Channels);
    p.channels = Some(8);
    assert_eq!(plan_track_write(&p).unwrap().args["channels"], 8);
    p.channels = Some(3);
    assert!(plan_track_write(&p).is_err());

    let mut p = tw(TrackWriteAction::Monitor);
    p.monitor = Some(1);
    p.channel = Some(2);
    let plan = plan_track_write(&p).unwrap();
    assert_eq!(plan.command, "track.set_monitor");
    assert_eq!(plan.args["monitor"], 1);
    p.channel = Some(20);
    assert!(plan_track_write(&p).is_err());
    let p = tw(TrackWriteAction::Monitor);
    assert!(plan_track_write(&p).is_err());

    let mut p = tw(TrackWriteAction::MasterSend);
    p.enabled = Some(false);
    assert_eq!(
        plan_track_write(&p).unwrap().command,
        "track.set_master_send"
    );
    let mut p = tw(TrackWriteAction::Rename);
    p.name = Some("Drums".into());
    let plan = plan_track_write(&p).unwrap();
    assert_eq!(plan.command, "track.rename");
    assert_eq!(plan.args["name"], "Drums");

    // Missing required field and negative index must fail before bridge.
    assert!(plan_track_write(&tw(TrackWriteAction::Volume)).is_err());
    let mut p = tw(TrackWriteAction::Mute);
    p.mute = Some(true);
    p.track_index = None;
    assert!(plan_track_write(&p).is_err());
}

#[test]
fn project_and_selection_planners() {
    use ProjectReadSection as S;
    for (sec, cmd) in [
        (S::Overview, "project.get_overview"),
        (S::ChangeCount, "project.get_change_count"),
        (S::Metadata, "project.get_metadata"),
        (S::Notes, "project.get_notes"),
        (S::NotesInfo, "project.get_notes_info"),
        (S::UndoState, "project.get_undo_state"),
    ] {
        let plan = plan_project_read(&ProjectReadParams { section: sec }).unwrap();
        assert_eq!(plan.command, cmd);
        assert!(plan.read_only);
    }

    assert_eq!(
        plan_selection_read(&SelectionReadParams {
            action: SelectionReadAction::Tracks
        })
        .unwrap()
        .command,
        "selection.get_selected_tracks"
    );
    assert_eq!(
        plan_selection_read(&SelectionReadParams {
            action: SelectionReadAction::Items
        })
        .unwrap()
        .command,
        "selection.get_selected_items"
    );
    assert_eq!(
        plan_selection_read(&SelectionReadParams {
            action: SelectionReadAction::Time
        })
        .unwrap()
        .command,
        "selection.get_time"
    );

    use SelectionWriteAction as W;
    let sw = |action, start, end| SelectionWriteParams {
        action,
        start,
        end,
        dry_run: None,
    };
    let p = plan_selection_write(&sw(W::SetTime, Some(1.0), Some(2.5))).unwrap();
    assert_eq!(p.command, "selection.set_time");
    assert_eq!(p.args["end"], 2.5);
    assert_eq!(
        plan_selection_write(&sw(W::SetLoop, Some(0.0), Some(4.0)))
            .unwrap()
            .command,
        "selection.set_loop"
    );
    assert!(plan_selection_write(&sw(W::SetLoop, None, Some(4.0))).is_err());
    assert_eq!(
        plan_selection_write(&sw(W::SelectAllItems, None, None))
            .unwrap()
            .command,
        "selection.select_all_items"
    );
    assert_eq!(
        plan_selection_write(&sw(W::DeselectAllTracks, None, None))
            .unwrap()
            .command,
        "selection.deselect_all_tracks"
    );
}

#[test]
fn transport_control_preserves_undo_and_metronome_special_cases() {
    use TransportAction as A;
    let tc = |action| TransportControlParams {
        action,
        seconds: None,
        bpm: None,
        numerator: None,
        denominator: None,
        rate: None,
        enabled: None,
        dry_run: None,
    };
    assert_eq!(
        plan_transport_control(&tc(A::Play)).unwrap().command,
        "transport.play"
    );
    assert_eq!(
        plan_transport_control(&tc(A::Stop)).unwrap().command,
        "transport.stop"
    );
    assert_eq!(
        plan_transport_control(&tc(A::Pause))
            .unwrap()
            .undo_label
            .as_deref(),
        Some("MCP: transport_pause")
    );
    assert_eq!(
        plan_transport_control(&tc(A::Record)).unwrap().command,
        "transport.record"
    );

    let mut p = tc(A::SetMetronome);
    p.dry_run = Some(true);
    let plan = plan_transport_control(&p).unwrap();
    assert_eq!(plan.command, "transport.set_metronome");
    assert_eq!(plan.undo_label, None);
    assert_eq!(plan.args, json!({"enabled": null, "dry_run": true}));

    assert!(plan_transport_control(&tc(A::SetBpm)).is_err());
    let mut p = tc(A::SetBpm);
    p.bpm = Some(120.0);
    assert_eq!(
        plan_transport_control(&p).unwrap().command,
        "transport.set_bpm"
    );
    p.bpm = Some(0.0);
    assert!(plan_transport_control(&p).is_err());

    let mut p = tc(A::SetTimeSignature);
    p.numerator = Some(6);
    p.denominator = Some(8);
    assert_eq!(
        plan_transport_control(&p).unwrap().command,
        "transport.set_time_signature"
    );
    p.denominator = None;
    assert!(plan_transport_control(&p).is_err());

    let mut p = tc(A::SetPosition);
    p.seconds = Some(12.5);
    assert_eq!(plan_transport_control(&p).unwrap().args["seconds"], 12.5);
    let mut p = tc(A::SetPlayrate);
    p.rate = Some(1.25);
    assert_eq!(
        plan_transport_control(&p).unwrap().command,
        "transport.set_playrate"
    );
}

#[test]
fn item_take_edit_validations() {
    let it = |action| ItemTakeEditParams {
        action,
        item_index: 1,
        item_guid: None,
        guid: None,
        take_index: None,
        name: None,
        semitones: None,
        rate: None,
        pitch_semitones: None,
        preserve_pitch: None,
        keep_length: None,
        track_index: None,
        dry_run: None,
    };
    assert_eq!(
        plan_item_take_edit(&it(ItemTakeEditAction::Add))
            .unwrap()
            .command,
        "item.take_add"
    );
    assert!(plan_item_take_edit(&it(ItemTakeEditAction::SetActive)).is_err());
    let mut p = it(ItemTakeEditAction::SetActive);
    p.take_index = Some(2);
    assert_eq!(plan_item_take_edit(&p).unwrap().args["take_index"], 2);

    let mut p = it(ItemTakeEditAction::SetPitch);
    p.semitones = Some(70.0);
    assert!(plan_item_take_edit(&p).is_err());
    p.semitones = Some(-5.0);
    assert_eq!(
        plan_item_take_edit(&p).unwrap().command,
        "item.take_set_pitch"
    );

    assert!(plan_item_take_edit(&it(ItemTakeEditAction::SetPlayrate)).is_err());
    let mut p = it(ItemTakeEditAction::SetPlayrate);
    p.rate = Some(200.0);
    assert!(plan_item_take_edit(&p).is_err());
    p.rate = Some(1.5);
    assert_eq!(
        plan_item_take_edit(&p).unwrap().command,
        "item.take_set_playrate"
    );

    assert!(plan_item_take_edit(&it(ItemTakeEditAction::Rename)).is_err());
    let mut p = it(ItemTakeEditAction::Rename);
    p.name = Some("Take 2".into());
    assert_eq!(plan_item_take_edit(&p).unwrap().command, "item.take_rename");
}

#[test]
fn send_edit_accepts_volume_pan_mute_channels_and_midi_channels() {
    let se = || SendEditParams {
        track_index: 0,
        send_index: 0,
        volume_db: None,
        pan: None,
        mute: None,
        mode: None,
        phase_inverted: None,
        mono: None,
        src_chan: None,
        dest_chan: None,
        midi_source_channel: None,
        midi_dest_channel: None,
        dry_run: None,
    };
    let mut p = se();
    assert_eq!(plan_send_edit(&p).unwrap_err().code, "INVALID_PARAMETER");
    p.volume_db = Some(-3.0);
    p.pan = Some(0.25);
    let plan = plan_send_edit(&p).unwrap();
    assert_eq!(plan.command, "send.edit");
    assert_eq!(plan.undo_label.as_deref(), Some("MCP: send_edit"));

    let mut p = se();
    p.src_chan = Some(1024);
    p.dest_chan = Some(2);
    let plan = plan_send_edit(&p).unwrap();
    assert_eq!(plan.args["src_chan"], 1024);

    let mut p = se();
    p.midi_source_channel = Some(0);
    p.midi_dest_channel = Some(16);
    assert!(plan_send_edit(&p).is_ok());
    p.midi_dest_channel = Some(32);
    assert!(plan_send_edit(&p).is_err());

    let mut p = se();
    p.src_chan = Some(-2);
    assert!(plan_send_edit(&p).is_err());
    let mut p = se();
    p.pan = Some(1.5);
    assert!(plan_send_edit(&p).is_err());
    let mut p = se();
    p.mode = Some("weird".into());
    assert!(plan_send_edit(&p).is_err());
    let mut p = se();
    p.track_index = -1;
    assert!(plan_send_edit(&p).is_err());

    let mut p = se();
    p.mute = Some(true);
    p.dry_run = Some(true);
    let plan = plan_send_edit(&p).unwrap();
    assert_eq!(plan.args["dry_run"], Value::Bool(true));
}

#[test]
fn track_get_allows_master_minus_one_and_transport_forwards_dry_run() {
    let g = plan_track_read(&TrackReadParams {
        action: TrackReadAction::Get,
        track_index: Some(-1),
        track_guid: None,
        track_name: None,
        compact: false,
    })
    .unwrap();
    assert_eq!(g.command, "track.get_info");
    assert_eq!(g.args, json!({"track_index": -1}));
    assert!(
        plan_track_read(&TrackReadParams {
            action: TrackReadAction::Get,
            track_index: Some(-2),
            track_guid: None,
            track_name: None,
            compact: false,
        })
        .is_err()
    );

    use TransportAction as A;
    for (action, cmd) in [
        (A::Play, "transport.play"),
        (A::Stop, "transport.stop"),
        (A::Pause, "transport.pause"),
        (A::Record, "transport.record"),
    ] {
        let plan = plan_transport_control(&TransportControlParams {
            action,
            seconds: None,
            bpm: None,
            numerator: None,
            denominator: None,
            rate: None,
            enabled: None,
            dry_run: Some(true),
        })
        .unwrap();
        assert_eq!(plan.command, cmd);
        assert_eq!(
            plan.args.get("dry_run").and_then(Value::as_bool),
            Some(true),
            "{cmd} dropped dry_run: {}",
            plan.args
        );
    }
}

#[test]
fn track_read_and_write_accept_track_guid_selector_and_reject_ambiguous_pair() {
    let tr = TrackReadParams {
        action: TrackReadAction::Get,
        track_index: None,
        track_guid: Some("{GUID-TRACK-7}".into()),
        track_name: None,
        compact: false,
    };
    let p = plan_track_read(&tr).unwrap();
    assert_eq!(p.command, "track.get_info");
    assert_eq!(p.args, json!({"track_guid": "{GUID-TRACK-7}"}));

    let both = TrackReadParams {
        action: TrackReadAction::Get,
        track_index: Some(7),
        track_guid: Some("{GUID-TRACK-7}".into()),
        track_name: None,
        compact: false,
    };
    assert!(plan_track_read(&both).is_err());

    let mut twp = tw(TrackWriteAction::Volume);
    twp.track_index = None;
    twp.track_guid = Some("{GUID-TRACK-9}".into());
    twp.volume_db = Some(-3.5);
    let wp = plan_track_write(&twp).unwrap();
    assert_eq!(wp.command, "track.set_volume");
    assert_eq!(wp.args["track_guid"], json!("{GUID-TRACK-9}"));
    assert!(wp.args.get("track_index").is_none());

    let mut no_sel = tw(TrackWriteAction::Volume);
    no_sel.track_index = None;
    assert!(plan_track_write(&no_sel).is_err());
}
