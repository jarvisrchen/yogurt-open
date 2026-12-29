use yogurt_prompts::{EnhanceCtx, Mode, Prompts, TEMPLATE_IDS};

#[test]
fn it_renders_enhance_with_notes_and_transcript() {
    let p = Prompts::load(Mode::Release).expect("load");
    let out = p
        .render_enhance(&EnhanceCtx {
            notes: "- pricing\n- timeline\n",
            transcript: r#"[{"ts_ms":120000,"channel":"mic","text":"We agreed on $14/mo"}]"#,
            template: None,
            suggest_titles: false,
        })
        .expect("render");
    assert!(out.contains("- pricing"), "notes substituted: {out}");
    assert!(out.contains("$14/mo"), "transcript substituted: {out}");
    assert!(
        out.contains("<user_notes>") && out.contains("<transcript>"),
        "prompt scaffolding present: {out}"
    );
    assert!(
        !out.contains("{format}"),
        "format placeholder rendered: {out}"
    );
}

#[test]
fn enhance_caps_headlines_but_not_details_actions_or_user_notes() {
    let prompts = Prompts::load(Mode::Release).unwrap();
    let notes = (1..=20)
        .map(|i| format!("- Note {i}\n"))
        .collect::<String>();
    for template in [None, Some("team-meeting")] {
        let out = prompts
            .render_enhance(&EnhanceCtx {
                notes: &notes,
                transcript: r#"[{"ts_ms":5400000,"channel":"me","text":"Priya owns the launch."}]"#,
                template,
                suggest_titles: false,
            })
            .unwrap();
        assert!(out.contains("[90:00] Priya owns the launch."));
        assert!(out.contains("about 5 new headline bullets"));
        assert!(out.contains("Details, action items, and the user's own lines do not count"));
        assert!(out.contains(&notes));
        assert!(!out.contains("One bullet per"));
        assert!(!out.contains("about 0 minutes"));
    }
}

fn enhance(transcript: serde_json::Value) -> String {
    Prompts::load(Mode::Release)
        .unwrap()
        .render_enhance(&EnhanceCtx {
            notes: "",
            transcript: &transcript.to_string(),
            template: None,
            suggest_titles: false,
        })
        .unwrap()
}

#[test]
fn enhance_headline_budget_follows_how_much_was_said() {
    for (words, budget) in [(10, 5), (1_800, 5), (3_600, 10), (6_000, 17), (20_000, 20)] {
        let out = enhance(serde_json::json!([
            {"ts_ms": 0, "channel": "them", "text": vec!["word"; words].join(" ")},
            {"ts_ms": 9_000_000, "channel": "system", "text": "[stt overloaded, many words that nobody said]"},
        ]));
        assert!(
            out.contains(&format!("about {budget} new headline bullets")),
            "{words} words: expected {budget}"
        );
    }
}

#[test]
fn a_meeting_heard_by_one_microphone_names_no_speaker() {
    let long = vec!["word"; 100].join(" ");
    let seg = |channel: &str, text: &str| serde_json::json!({"ts_ms": 5000, "channel": channel, "text": text});
    for (segs, one_microphone) in [
        (vec![seg("me", &long)], true),
        // The phone records a room as `them`.
        (vec![seg("them", &long)], true),
        // A stray word on the silent channel does not make a call.
        (vec![seg("me", &long), seg("them", "Okay.")], true),
        (
            vec![
                seg("me", &long),
                seg("them", "Sure, that works for me, send it over."),
            ],
            false,
        ),
        // A call the user mostly listened to.
        (
            vec![seg("them", &long), seg("me", "I will send it.")],
            false,
        ),
        // An import that names its speakers.
        (
            vec![
                seg("them", "Dana: I will send the contract"),
                seg("them", "Omar: I will call the city"),
            ],
            false,
        ),
    ] {
        let out = enhance(serde_json::json!(segs));
        assert_eq!(
            out.contains("One microphone recorded everyone"),
            one_microphone
        );
        assert_eq!(out.contains("`me` is the user"), !one_microphone);
        assert_eq!(
            out.contains("[00:05] me: ") || out.contains("[00:05] them: "),
            !one_microphone,
            "{out}"
        );
        assert!(!out.contains("{owners}") && !out.contains("{speakers}"));
    }
}

#[test]
fn it_serves_chat_system_unmodified() {
    let p = Prompts::load(Mode::Release).expect("load");
    let s = p.chat_system().expect("read");
    assert!(
        s.contains("watching a meeting"),
        "chat-system prompt loaded: {s}"
    );
}

#[test]
fn it_does_not_html_escape_special_chars_in_notes() {
    let p = Prompts::load(Mode::Release).expect("load");
    let out = p
        .render_enhance(&EnhanceCtx {
            notes: "use <emphasis> & friends",
            transcript: "[]",
            template: None,
            suggest_titles: false,
        })
        .unwrap();
    assert!(
        out.contains("<emphasis>"),
        "must not escape — see set_default_formatter: {out}"
    );
    assert!(out.contains("& friends"), "must not escape &: {out}");
}

#[test]
fn every_template_loads_in_both_modes() {
    for mode in [Mode::Release, Mode::Dev] {
        let p = Prompts::load(mode).expect("load");
        let all = p.templates().expect("templates");
        assert_eq!(all.len(), TEMPLATE_IDS.len());
        for (t, id) in all.iter().zip(TEMPLATE_IDS) {
            assert_eq!(t.id, id);
            assert!(!t.name.is_empty() && !t.when.is_empty() && !t.body.is_empty());
        }
        assert_eq!(
            all[0].id, "general",
            "general is the fallback and listed first"
        );
        assert!(p.template("nope").unwrap().is_none());
    }
}

#[test]
fn auto_mode_lists_every_format_and_forced_mode_only_one() {
    let p = Prompts::load(Mode::Release).expect("load");
    let auto = p
        .render_enhance(&EnhanceCtx {
            notes: "",
            transcript: "[]",
            template: None,
            suggest_titles: false,
        })
        .unwrap();
    for id in TEMPLATE_IDS {
        assert!(
            auto.contains(&format!("### {id}\n")),
            "auto lists {id}: {auto}"
        );
    }
    let forced = p
        .render_enhance(&EnhanceCtx {
            notes: "",
            transcript: "[]",
            template: Some("standup"),
            suggest_titles: false,
        })
        .unwrap();
    assert!(forced.contains("Note format: Standup"), "{forced}");
    assert!(forced.contains("## Blockers"), "{forced}");
    assert!(
        !forced.contains("### general"),
        "forced mode names one format: {forced}"
    );
    assert!(
        !forced.contains("## Proposal"),
        "no other format's sections: {forced}"
    );
    assert!(p
        .render_enhance(&EnhanceCtx {
            notes: "",
            transcript: "[]",
            template: Some("nope"),
            suggest_titles: false,
        })
        .is_err());
}

#[test]
fn it_renders_live_recap_with_earlier_bullets_and_new_lines() {
    for mode in [Mode::Release, Mode::Dev] {
        let p = Prompts::load(mode).expect("load");
        let out = p
            .render_live_recap(
                "- [05:55] Dana proposes $18/month",
                "[08:20] them: Finance wants the annual discount <= 15%",
            )
            .unwrap();
        assert!(out.contains("- [05:55] Dana proposes $18/month"), "{out}");
        assert!(
            out.contains("[08:20] them: Finance wants the annual discount <= 15%"),
            "{out}"
        );
        assert!(out.contains("at most 4 new bullets"), "{out}");
        assert!(
            !out.contains("{earlier}") && !out.contains("{lines}"),
            "{out}"
        );

        let first = p.render_live_recap("", "[00:42] me: hi").unwrap();
        assert!(first.contains("(no bullets yet)"), "{first}");
    }
}

#[test]
fn it_asks_for_titles_only_when_told_to() {
    let p = Prompts::load(Mode::Release).expect("load");
    let render = |suggest_titles| {
        p.render_enhance(&EnhanceCtx {
            notes: "",
            transcript: "[]",
            template: Some("standup"),
            suggest_titles,
        })
        .unwrap()
    };
    assert!(render(true).contains("`titles: <name> | <name> | <name>`"));
    assert!(!render(false).contains("titles:"));
}
