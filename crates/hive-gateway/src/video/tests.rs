//! The studio's project routes against a real HiveDB in a temporary home. Nothing here reaches Gemini or ElevenLabs.
use super::*;
use std::sync::Arc;

fn app() -> (tempfile::TempDir, Arc<App>) {
    let home = tempfile::tempdir().unwrap();
    crate::server::tests::seed(home.path(), "http://127.0.0.1:1");
    let app = Arc::new(App::open(home.path().to_owned()).unwrap());
    (home, app)
}

fn call(app: &Arc<App>, method: &str, path: &str, body: Value) -> (u16, Value) {
    let bytes = if body.is_null() {
        vec![]
    } else {
        serde_json::to_vec(&body).unwrap()
    };
    set_current(app);
    route(app, "u1", method, path, &bytes)
        .unwrap()
        .expect("route handled")
}

fn make(app: &Arc<App>) -> String {
    let (status, out) = call(
        app,
        "POST",
        "/api/video/projects",
        json!({"title":"  Mi reel  ","brief":"idea"}),
    );
    assert_eq!(status, 201, "{out}");
    out["project"]["id"].as_str().unwrap().to_owned()
}

fn patch(app: &Arc<App>, id: &str, body: Value) -> (u16, Value) {
    call(app, "PATCH", &format!("/api/video/projects/{id}"), body)
}

#[test]
fn a_project_is_created_with_defaults_and_listed_for_its_owner_only() {
    let (_home, app) = app();
    let id = make(&app);
    let (_, got) = call(
        &app,
        "GET",
        &format!("/api/video/projects/{id}"),
        Value::Null,
    );
    let p = &got["project"];
    assert_eq!(p["title"], "Mi reel");
    assert_eq!(p["aspect_ratio"], "9:16");
    assert_eq!(p["resolution"], "720p");
    assert_eq!(p["target_seconds"], 15);
    assert_eq!(p["status"], "draft");
    assert_eq!(p["identity"]["preset"], "swiss");
    assert_eq!(p["style"]["music"]["enabled"], true);
    assert_eq!(p["cost"]["total_usd"], 0.0);
    assert_eq!(
        call(&app, "GET", "/api/video/projects", Value::Null).1["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // another person neither sees nor opens it
    let other = route(&app, "u2", "GET", &format!("/api/video/projects/{id}"), &[])
        .unwrap()
        .unwrap();
    assert_eq!(other.0, 404);
    assert!(
        route(&app, "u2", "GET", "/api/video/projects", &[])
            .unwrap()
            .unwrap()
            .1["projects"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn creation_is_validated() {
    let (_home, app) = app();
    assert_eq!(
        call(&app, "POST", "/api/video/projects", json!({"title":"  "})).0,
        400
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/video/projects",
            json!({"title":"x","aspect_ratio":"4:3"})
        )
        .0,
        400
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/video/projects",
            json!({"title":"x","resolution":"8k"})
        )
        .0,
        400
    );
    assert_eq!(
        call(
            &app,
            "POST",
            "/api/video/projects",
            json!({"title":"x","target_seconds":200})
        )
        .0,
        400
    );
    let (status, out) = call(
        &app,
        "POST",
        "/api/video/projects",
        json!({"title":"x","narrator":{"voice_id":"nar"},"identity":{"preset":"velvet"}}),
    );
    assert_eq!(status, 201);
    assert_eq!(
        out["project"]["narrator"]["voice_settings"]["mode"],
        "narration"
    );
    assert_eq!(out["project"]["identity"]["accent"], "#C9A84C");
}

#[test]
fn scenes_cost_money_but_cards_do_not() {
    let (_home, app) = app();
    let id = make(&app);
    let (status, out) = patch(
        &app,
        &id,
        json!({"scenes":[
            {"seconds":5,"prompt":"un paisaje"},
            {"seconds":4,"source":"card","card":{"kind":"stat","value":"73 %","title":"adoptan IA"}},
            {"seconds":3,"source":"image","prompt":"producto sobre mesa"},
        ]}),
    );
    assert_eq!(status, 200, "{out}");
    let p = &out["project"];
    assert_eq!(p["status"], "ready");
    assert_eq!(p["scenes"][1]["prompt"], "adoptan IA · 73 %");
    assert_eq!(p["scenes"][1]["character_ids"], json!([]));
    // 5 s clip 0.35 + image 0.04 + music 0.08
    assert_eq!(p["cost"]["total_usd"], 0.47);
    assert_eq!(p["cost"]["pending_scenes"], 3);
    assert_eq!(p["fx_suggestions"].as_array().unwrap().len(), 3);
}

#[test]
fn a_card_without_content_and_a_scene_without_text_are_refused() {
    let (_home, app) = app();
    let id = make(&app);
    let (status, out) = patch(
        &app,
        &id,
        json!({"scenes":[{"seconds":4,"source":"card","card":{"kind":"stat"}}]}),
    );
    assert_eq!(status, 400);
    assert!(
        out["error"]
            .as_str()
            .unwrap()
            .contains("tarjeta de gráficos")
    );
    assert_eq!(
        patch(&app, &id, json!({"scenes":[{"seconds":4,"prompt":""}]})).0,
        400
    );
    assert_eq!(
        patch(&app, &id, json!({"scenes":[{"seconds":2,"prompt":"x"}]})).0,
        400
    );
    let many: Vec<Value> = (0..7).map(|_| json!({"seconds":15,"prompt":"x"})).collect();
    let (status, out) = patch(&app, &id, json!({"scenes": many}));
    assert_eq!(status, 400);
    assert!(out["error"].as_str().unwrap().contains("máximo es 90"));
}

#[test]
fn approving_needs_gemini_and_a_change_of_cost_revokes_it() {
    let (_home, app) = app();
    let id = make(&app);
    patch(&app, &id, json!({"scenes":[{"seconds":4,"prompt":"a"}]}));
    let (status, out) = call(
        &app,
        "POST",
        &format!("/api/video/projects/{id}/approve"),
        Value::Null,
    );
    assert_eq!((status, out["code"].as_str()), (412, Some("no_key")));
    app.db
        .col_put(
            "secrets",
            "provider:gemini:api_key",
            &json!({"ciphertext":"x:y","iv":"z"}),
            PutOptions::default(),
        )
        .unwrap();
    let (status, out) = call(
        &app,
        "POST",
        &format!("/api/video/projects/{id}/approve"),
        Value::Null,
    );
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["project"]["approved_cost_usd"], 0.36);
    // editing a scene changes what is paid: the approval is gone
    let (_, out) = patch(&app, &id, json!({"scenes":[{"seconds":6,"prompt":"a"}]}));
    assert!(out["project"]["approved_cost_usd"].is_null());
    assert!(out["project"]["approved_at"].is_null());
    let (_, out) = call(
        &app,
        "POST",
        &format!("/api/video/projects/{id}/revoke"),
        Value::Null,
    );
    assert!(out["project"]["approved_cost_usd"].is_null());
}

#[test]
fn a_finished_scene_keeps_its_clip_when_nothing_about_it_changed() {
    let (_home, app) = app();
    let id = make(&app);
    let (_, out) = patch(
        &app,
        &id,
        json!({"scenes":[{"seconds":4,"prompt":"a","dialogue":"Hola"}]}),
    );
    let scene_id = out["project"]["scenes"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // the production would mark it done and save its clip
    mutate(&app, "u1", &id, &|p| {
        p["scenes"][0]["status"] = json!("done");
        p["scenes"][0]["path"] = json!("/clip.mp4");
        p["final_path"] = json!("/reel.mp4");
        Ok(())
    })
    .unwrap();
    // same scene, only the graphic and the effect change: the clip stays, the final reel is redone
    let (_, out) = patch(
        &app,
        &id,
        json!({"scenes":[{"id":scene_id,"seconds":4,"prompt":"a","dialogue":"Hola","fx":"radio","graphic":{"kind":"title","text":"Hola"}}]}),
    );
    let s = &out["project"]["scenes"][0];
    assert_eq!(s["status"], "done");
    assert_eq!(s["path"], "/clip.mp4");
    assert_eq!(s["fx"], "radio");
    assert_eq!(s["graphic"]["text"], "Hola");
    assert!(out["project"]["final_path"].is_null());
    assert_eq!(out["project"]["cost"]["pending_scenes"], 0);
    // changing the dialogue does invalidate the clip
    let (_, out) = patch(
        &app,
        &id,
        json!({"scenes":[{"id":scene_id,"seconds":4,"prompt":"a","dialogue":"Adiós"}]}),
    );
    assert_eq!(out["project"]["scenes"][0]["status"], "pending");
    assert!(out["project"]["scenes"][0]["path"].is_null());
}

#[test]
fn changing_the_format_or_the_resolution_remakes_every_clip() {
    let (_home, app) = app();
    let id = make(&app);
    patch(&app, &id, json!({"scenes":[{"seconds":4,"prompt":"a"}]}));
    mutate(&app, "u1", &id, &|p| {
        p["scenes"][0]["status"] = json!("done");
        p["scenes"][0]["path"] = json!("/c.mp4");
        Ok(())
    })
    .unwrap();
    let (_, out) = patch(&app, &id, json!({"resolution":"1080p"}));
    assert_eq!(out["project"]["scenes"][0]["status"], "pending");
    assert!(out["project"]["scenes"][0]["path"].is_null());
    // 4 s * 0.104 + music 0.08
    assert_eq!(out["project"]["cost"]["total_usd"], 0.496);
    assert_eq!(patch(&app, &id, json!({"aspect_ratio":"1:1"})).0, 400);
}

#[test]
fn a_new_identity_preset_redraws_cards_and_moves_the_accent() {
    let (_home, app) = app();
    let id = make(&app);
    patch(
        &app,
        &id,
        json!({"scenes":[{"seconds":4,"source":"card","card":{"kind":"title","title":"Hola"}}]}),
    );
    mutate(&app, "u1", &id, &|p| {
        p["scenes"][0]["status"] = json!("done");
        p["scenes"][0]["path"] = json!("/c.mp4");
        Ok(())
    })
    .unwrap();
    let (_, out) = patch(&app, &id, json!({"identity":{"preset":"drift"}}));
    let p = &out["project"];
    assert_eq!(p["identity"]["accent"], "#19C3A6");
    assert_eq!(p["style"]["graphics"]["accent"], "#19C3A6");
    assert_eq!(p["scenes"][0]["status"], "pending");
    // adjusting one color keeps the rest of the current identity and marks it custom
    let (_, out) = patch(&app, &id, json!({"identity":{"accent":"#ff0000"}}));
    assert_eq!(out["project"]["identity"]["preset"], "drift");
    assert_eq!(out["project"]["identity"]["accent"], "#FF0000");
}

#[test]
fn characters_keep_their_face_and_scenes_lose_removed_characters() {
    let (_home, app) = app();
    let id = make(&app);
    let (status, out) = patch(
        &app,
        &id,
        json!({"characters":[{"name":"Ana","description":"joven","voice_id":"v1","voice_name":"Voz"}]}),
    );
    assert_eq!(status, 200, "{out}");
    let cid = out["project"]["characters"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        out["project"]["characters"][0]["voice_settings"]["fx"],
        "studio"
    );
    mutate(&app, "u1", &id, &|p| {
        p["characters"][0]["face_path"] = json!("/cara.png");
        p["characters"][0]["face_consent"] = json!(true);
        Ok(())
    })
    .unwrap();
    patch(
        &app,
        &id,
        json!({"scenes":[{"seconds":4,"prompt":"a","character_ids":[cid.clone()]}]}),
    );
    // editing the description keeps the user's face
    let (_, out) = patch(
        &app,
        &id,
        json!({"characters":[{"id":cid,"name":"Ana","description":"mayor"}]}),
    );
    assert_eq!(out["project"]["characters"][0]["face_path"], "/cara.png");
    assert_eq!(out["project"]["characters"][0]["voice_id"], "v1");
    // removing the character takes it out of the scenes
    let (_, out) = patch(&app, &id, json!({"characters":[]}));
    assert_eq!(out["project"]["scenes"][0]["character_ids"], json!([]));
    assert_eq!(patch(&app, &id, json!({"characters":[{"name":""}]})).0, 400);
    let five: Vec<Value> = (0..5).map(|i| json!({"name":format!("p{i}")})).collect();
    assert_eq!(patch(&app, &id, json!({"characters":five})).0, 400);
}

#[test]
fn style_and_subtitles_only_redo_the_join() {
    let (_home, app) = app();
    let id = make(&app);
    mutate(&app, "u1", &id, &|p| {
        p["final_path"] = json!("/reel.mp4");
        Ok(())
    })
    .unwrap();
    let (_, out) = patch(
        &app,
        &id,
        json!({"style":{"transition":{"type":"zoomin","duration":9},"music":{"volume":0.3}}}),
    );
    let p = &out["project"];
    assert_eq!(p["style"]["transition"]["type"], "zoomin");
    assert_eq!(p["style"]["transition"]["duration"], 1.0);
    assert_eq!(p["style"]["music"]["volume"], 0.3);
    assert!(p["final_path"].is_null());
    assert_eq!(p["style"]["subtitles"]["preset"], "classic");
    mutate(&app, "u1", &id, &|p| {
        p["final_path"] = json!("/reel.mp4");
        Ok(())
    })
    .unwrap();
    let (_, out) = patch(&app, &id, json!({"subtitles":false}));
    assert_eq!(out["project"]["subtitles"], false);
    assert!(out["project"]["final_path"].is_null());
}

#[test]
fn a_producing_project_cannot_be_edited_or_deleted_and_producing_needs_a_gemini_key() {
    let (_home, app) = app();
    let id = make(&app);
    mutate(&app, "u1", &id, &|p| {
        p["status"] = json!("producing");
        Ok(())
    })
    .unwrap();
    assert_eq!(patch(&app, &id, json!({"title":"otro"})).0, 409);
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/video/projects/{id}"),
            Value::Null
        )
        .0,
        409
    );
    let (status, out) = call(
        &app,
        "POST",
        &format!("/api/video/projects/{id}/produce"),
        Value::Null,
    );
    // without a Gemini key nothing starts
    assert_eq!((status, out["code"].as_str()), (412, Some("no_key")));
    mutate(&app, "u1", &id, &|p| {
        p["status"] = json!("draft");
        Ok(())
    })
    .unwrap();
    assert_eq!(
        call(
            &app,
            "DELETE",
            &format!("/api/video/projects/{id}"),
            Value::Null
        )
        .0,
        200
    );
    assert_eq!(
        call(
            &app,
            "GET",
            &format!("/api/video/projects/{id}"),
            Value::Null
        )
        .0,
        404
    );
}

#[test]
fn the_status_describes_the_studio() {
    let (_home, app) = app();
    let (_, s) = call(&app, "GET", "/api/video/status", Value::Null);
    assert_eq!(s["enabled"], false);
    assert_eq!(s["voice_enabled"], false);
    assert_eq!(s["video_model"], "gemini-omni-1.2-flash");
    assert_eq!(s["voice_defaults"]["stability"], 0.0);
    assert_eq!(s["limits"]["max_scenes"], 20);
    assert_eq!(s["voice_fx"].as_array().unwrap().len(), 9);
    assert_eq!(s["identity_presets"].as_array().unwrap().len(), 6);
    assert_eq!(s["price_per_second_usd"]["720p"], 0.07);
    assert!(
        route(&app, "u1", "GET", "/api/other", &[])
            .unwrap()
            .is_none()
    );
}

#[test]
fn effects_are_suggested_by_simple_rules() {
    assert_eq!(fx::suggest("", "", ""), None);
    assert_eq!(
        fx::suggest("[whispering] ven", "", "").unwrap().0,
        "intimate"
    );
    assert_eq!(
        fx::suggest("Te llamo por teléfono", "", "").unwrap().0,
        "telephone"
    );
    assert_eq!(
        fx::suggest("Hola", "una catedral vacía", "").unwrap().0,
        "hall"
    );
    assert_eq!(fx::suggest("Hola a todos", "", "").unwrap().0, "studio");
}

#[test]
fn the_studio_chain_adapts_to_the_tone_of_the_voice() {
    let dark = fx::studio_filter_for(&fx::Tone {
        low: -25.3,
        pres: -37.8,
        air: -46.1,
    });
    let bright = fx::studio_filter_for(&fx::Tone {
        low: -17.7,
        pres: -33.5,
        air: -36.4,
    });
    assert!(dark.contains("equalizer=f=2800:t=q:w=1:g=5.9"), "{dark}");
    assert!(dark.contains("treble=g=7.2:f=7000"), "{dark}");
    assert!(
        bright.contains("equalizer=f=2800:t=q:w=1:g=7.8"),
        "{bright}"
    );
    assert!(bright.contains("treble=g=3.7:f=7000"), "{bright}");
    assert_eq!(fx::filter("none"), "");
    assert!(fx::filter("radio").contains("lowpass=f=4200"));
}

#[test]
fn identity_presets_are_readable_and_custom_colors_are_checked() {
    assert_eq!(
        identity::normalize(&json!({"bg":"#ffffff"}))["preset"],
        "custom"
    );
    assert_eq!(identity::normalize(&json!({"bg":"rojo"}))["bg"], "#0F1218");
    assert_eq!(
        identity::normalize(&json!({"preset":"soft"}))["bg"],
        "#F6EFE7"
    );
    // the same presets the TypeScript side flags: only "soft" has an accent that barely stands out
    for p in identity::PRESETS.iter() {
        let id = identity::normalize(&json!({"preset": p.preset}));
        let expected = usize::from(p.preset == "soft");
        assert_eq!(
            identity::issues(&id).len(),
            expected,
            "{}: {:?}",
            p.preset,
            identity::issues(&id)
        );
    }
    let bad = identity::normalize(&json!({"bg":"#111111","fg":"#222222","accent":"#131313"}));
    assert_eq!(identity::issues(&bad).len(), 2);
    assert!((identity::contrast_ratio("#000000", "#FFFFFF") - 21.0).abs() < 0.01);
}

mod faces {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    /// A tiny but real PNG header is enough: the type is read from the content.
    fn png() -> String {
        let mut b = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        b.extend_from_slice(&[7u8; 64]);
        STANDARD.encode(b)
    }

    fn with_character(app: &Arc<App>) -> (String, String) {
        let id = make(app);
        let (s, out) = patch(
            app,
            &id,
            json!({"characters":[{"name":"Ana","description":"chaqueta roja","voice_id":"v1","voice_name":"Voz"}]}),
        );
        assert_eq!(s, 200, "{out}");
        let cid = out["project"]["characters"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        (id, cid)
    }

    #[test]
    fn a_face_needs_consent_and_a_real_image() {
        let (_home, app) = app();
        let (id, cid) = with_character(&app);
        let path = format!("/api/video/projects/{id}/characters/{cid}/face");
        let (s, out) = call(
            &app,
            "POST",
            &path,
            json!({"image_b64": png(), "consent": false}),
        );
        assert_eq!(s, 400, "{out}");
        assert!(out["error"].as_str().unwrap().contains("Confirma"));
        let text = STANDARD.encode(b"no soy una imagen");
        let (s, out) = call(
            &app,
            "POST",
            &path,
            json!({"image_b64": text, "consent": true}),
        );
        assert_eq!(s, 400, "{out}");
        assert!(out["error"].as_str().unwrap().contains("JPEG"));
    }

    #[test]
    fn a_face_is_saved_listed_as_an_avatar_and_reused_without_duplicates() {
        let (home, app) = app();
        let (id, cid) = with_character(&app);
        let path = format!("/api/video/projects/{id}/characters/{cid}/face");
        let (s, out) = call(
            &app,
            "POST",
            &path,
            json!({"image_b64": png(), "consent": true}),
        );
        assert_eq!(s, 200, "{out}");
        let c = &out["project"]["characters"][0];
        assert_eq!(c["face_consent"], true);
        let face = c["face_path"].as_str().unwrap().to_owned();
        assert!(std::path::Path::new(&face).exists());

        let (_, lib) = call(&app, "GET", "/api/video/avatars", Value::Null);
        let list = lib["avatars"].as_array().unwrap();
        assert_eq!(list.len(), 1, "{lib}");
        assert_eq!(list[0]["name"], "Ana");
        assert_eq!(list[0]["voice_id"], "v1");
        assert_eq!(list[0]["available"], true);
        let aid = list[0]["id"].as_str().unwrap().to_owned();

        // The same photo in another reel does not duplicate the avatar.
        let (id2, cid2) = with_character(&app);
        let (s, _) = call(
            &app,
            "POST",
            &format!("/api/video/projects/{id2}/characters/{cid2}/face"),
            json!({"image_b64": png(), "consent": true}),
        );
        assert_eq!(s, 200);
        let (_, lib) = call(&app, "GET", "/api/video/avatars", Value::Null);
        assert_eq!(lib["avatars"].as_array().unwrap().len(), 1, "{lib}");

        // A new reel can start from the avatar: face and voice come with it.
        let (s, out) = call(
            &app,
            "POST",
            "/api/video/projects",
            json!({"title":"Con avatar","avatar_id": aid}),
        );
        assert_eq!(s, 201, "{out}");
        let c = &out["project"]["characters"][0];
        assert_eq!(c["name"], "Ana");
        assert_eq!(c["face_path"], face);
        assert_eq!(c["voice_id"], "v1");

        // Renaming and removing: the photo is never deleted.
        let (s, out) = call(
            &app,
            "PATCH",
            &format!("/api/video/avatars/{aid}"),
            json!({"name":"Ana Paz"}),
        );
        assert_eq!(s, 200, "{out}");
        assert_eq!(out["avatar"]["name"], "Ana Paz");
        assert_eq!(
            call(
                &app,
                "DELETE",
                &format!("/api/video/avatars/{aid}"),
                Value::Null
            )
            .0,
            200
        );
        assert!(std::path::Path::new(&face).exists());
        assert_eq!(
            call(&app, "GET", "/api/video/avatars", Value::Null).1["avatars"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        drop(home);
    }

    #[test]
    fn changing_the_face_redoes_the_scenes_and_clearing_it_drops_the_consent() {
        let (_home, app) = app();
        let (id, cid) = with_character(&app);
        patch(
            &app,
            &id,
            json!({"scenes":[{"seconds":6,"prompt":"Ana saluda","character_ids":[cid.clone()],"dialogue":"Hola"}]}),
        );
        let path = format!("/api/video/projects/{id}/characters/{cid}/face");
        call(
            &app,
            "POST",
            &path,
            json!({"image_b64": png(), "consent": true}),
        );
        let (s, out) = call(&app, "DELETE", &path, Value::Null);
        assert_eq!(s, 200, "{out}");
        let c = &out["project"]["characters"][0];
        assert_eq!(c["face_consent"], false);
        assert!(c["face_path"].is_null());
        assert_eq!(out["project"]["scenes"][0]["status"], "pending");
    }

    #[test]
    fn the_character_image_asks_for_the_gemini_key_first() {
        let (_home, app) = app();
        let (id, cid) = with_character(&app);
        let (s, out) = call(
            &app,
            "POST",
            &format!("/api/video/projects/{id}/characters/{cid}/image"),
            Value::Null,
        );
        assert_eq!(s, 412, "{out}");
        assert_eq!(out["code"], "no_key");
    }

    #[test]
    fn an_avatar_of_somebody_else_does_not_exist_for_me() {
        let (_home, app) = app();
        let id = make(&app);
        let (s, out) = call(
            &app,
            "POST",
            &format!("/api/video/projects/{id}/avatars/nope"),
            Value::Null,
        );
        assert_eq!(s, 404, "{out}");
    }
}
