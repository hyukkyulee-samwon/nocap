//! One chat handed from CLI to CLI: each CLI keeps its session, is told only what it missed, and is started no more often
//! than it has to be. The CLIs are fakes, so nothing here reaches a real one, a login or the network.
//!
//! The harness is compiled in, so its own unit tests are in this binary too. To run only the tests below:
//! `cargo test --test cli_switch_efficiency_invariants cli_switch::`

#[allow(dead_code)]
#[path = "../src/harness/mod.rs"]
mod harness;

mod cli_switch {
    use super::harness::{ClaudeApiLaunchEnv, HarnessManager, ReplayResult};
    use Provider::{Antigravity, Claude, Codex};
    use chat_protocol::{HarnessEventPayload as Payload, *};
    use serde_json::json;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
        sync::{
            Arc, LazyLock,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use tokio::time::timeout;
    use uuid::Uuid;

    /// Where [`SCRIPT`] is installed. macOS vets every new executable before it first runs, which takes half a second or
    /// more on a busy machine, so one copy is kept in the target directory and every chat gets links of its own to it.
    static FAKES: LazyLock<PathBuf> = LazyLock::new(|| {
        let kept = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-switch-fakes");
        if fs::read_to_string(&kept).is_ok_and(|old| old == SCRIPT) {
            return kept;
        }
        let new = kept.with_extension(uid());
        fs::write(&new, SCRIPT).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(Command::new(&new).status().unwrap().success());
        fs::rename(new, &kept).unwrap();
        kept
    });

    /// One chat, and a folder of its own with the fakes and what they wrote down.
    struct Chat {
        m: HarnessManager,
        id: String,
        dir: PathBuf,
        /// The chat as it was created, which is all a client ever loads. From there it follows the events.
        start: ThreadSnapshot,
        /// How often an API session of Claude's was given up.
        revoked: Arc<AtomicUsize>,
    }
    impl Chat {
        async fn new(on: Provider, settings: Option<ProviderSettings>) -> Self {
            let dir = FAKES.with_file_name(format!("cli-switch-{}", uid()));
            fs::create_dir(&dir).unwrap();
            let [codex, claude, agy] = [Codex, Claude, Antigravity].map(|cli| {
                let link = dir.join(cli.as_str());
                fs::hard_link(FAKES.as_path(), &link).unwrap();
                link
            });
            // Not with the real home, where the harness would find this Mac's Antigravity app and Codex login.
            let m = HarnessManager::with_binaries(codex, claude, agy).with_workspace_home(dir.clone());
            let revoked = Arc::new(AtomicUsize::new(0));
            let count = revoked.clone();
            m.set_claude_api_hooks(
                Arc::new(|_, account_id| {
                    let api_key_or_token = "fake-key".into();
                    let launch = ClaudeApiLaunchEnv { account_id, api_key_or_token, base_url: None, tracked_by_proxy: true };
                    Box::pin(async { Ok(launch) })
                }),
                Arc::new(|_, _, _, _, _| {}),
                Arc::new(move |_| {
                    count.fetch_add(1, Ordering::Relaxed);
                }),
            );
            // Without a first prompt, which would become the title and so a line of every handover.
            let cwd = Some(dir.display().to_string());
            let id = m.create_thread(on, cwd, None, settings, None, &uid()).await.unwrap().thread_id;
            let start = m.get_snapshot(&id).unwrap();
            Self { m, id, dir, start, revoked }
        }

        fn snapshot(&self) -> ThreadSnapshot {
            self.m.get_snapshot(&self.id).unwrap()
        }

        /// Where the chat stands, as `cl-1 | Codex(cx-1, birch), Antigravity(-, -)`: the session in use, then each entry of
        /// `cli_sessions` with its session and the last exchange it knows of. `-` is `None`.
        fn state(&self) -> String {
            // Every step is looked at through such a client, which has to see the chat as it really is.
            let mut client = OrderedThreadState::from_snapshot(self.start.clone());
            for event in self.events_since(&self.start) {
                assert_eq!(client.apply_event(event), ApplyOutcome::Applied(1));
            }
            assert_eq!(client.snapshot, self.snapshot());
            let ThreadSnapshot { thread, items, .. } = client.snapshot;
            let session = |id: Option<String>| id.unwrap_or_else(|| "-".into());
            let mut kept = thread.cli_sessions;
            kept.sort_by_key(|s| s.provider); // Their order is not a promise.
            let kept: Vec<_> = kept
                .into_iter()
                .map(|s| {
                    let seen = s.seen_item_id.map_or("-", |id| {
                        let item = items.iter().find(|i| i.id == id);
                        exchange(&item.expect("a CLI knows of an item that is not in the chat").text)
                    });
                    format!("{:?}({}, {seen})", s.provider, session(s.native_resume_id))
                })
                .collect();
            let kept = if kept.is_empty() { "none".into() } else { kept.join(", ") };
            format!("{} | {kept}", session(thread.native_resume_id))
        }

        /// The first snapshot that is `ready`. The limit is only there to end a failing test.
        async fn until(&self, ready: impl Fn(&ThreadSnapshot) -> bool) -> ThreadSnapshot {
            let mut events = self.m.subscribe_thread(&self.id).unwrap();
            let wait = async {
                loop {
                    let now = self.snapshot();
                    if ready(&now) {
                        return now;
                    }
                    events.recv().await.unwrap();
                }
            };
            timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("timed out: {:#?}", self.snapshot()))
        }

        /// One exchange. The answer has to come from the CLI in charge, and whole.
        async fn say(&self, prompt: &str) -> String {
            self.m.send_turn(&self.id, prompt, None, &uid()).await.unwrap();
            let now = self.until(|s| s.thread.active_turn_id.is_none()).await;
            assert_eq!(now.items.last().unwrap().text, format!("{}: {prompt}", now.thread.provider.as_str()));
            self.state()
        }

        /// Starts a turn that stays open until [`Self::release`]. Its answer has begun, and nothing more happens until then.
        async fn hold(&self, prompt: &str) -> ThreadSnapshot {
            let turn = Some(self.m.send_turn(&self.id, prompt, None, &uid()).await.unwrap().turn_id);
            let begun = |i: &ChatItem| i.role == ChatRole::Assistant && i.turn_id == turn && !i.text.is_empty();
            self.until(|s| s.items.last().is_some_and(begun)).await
        }
        async fn release(&self) -> ThreadSnapshot {
            fs::write(self.dir.join("release"), "").unwrap();
            self.until(|s| s.thread.active_turn_id.is_none()).await
        }

        /// Lets another CLI take over, with `settings` or else with those it last had here.
        async fn switch(&self, to: Provider, settings: Option<ProviderSettings>) -> String {
            let thread = self.m.switch_cli(&self.id, to, settings, &uid()).await.unwrap();
            assert_eq!(thread.provider, to);
            self.state()
        }
        /// Why the chat may not go to another CLI now. Asking must not change anything.
        async fn refused(&self, to: Provider, settings: Option<ProviderSettings>) -> String {
            let before = self.snapshot();
            let why = self.m.switch_cli(&self.id, to, settings, &uid()).await.unwrap_err();
            assert_eq!(self.snapshot(), before);
            why
        }

        /// Changes the settings of the CLI in charge, which is no reason to touch any session.
        async fn set(&self, settings: ProviderSettings) -> String {
            let before = self.snapshot().thread;
            let after = self.m.update_settings(&self.id, settings.clone()).await.unwrap();
            assert_eq!((after.native_resume_id, after.cli_sessions), (before.native_resume_id, before.cli_sessions));
            assert_eq!(after.settings, settings);
            self.state()
        }
        /// The settings `cli` will come back to.
        fn kept(&self, cli: Provider) -> ProviderSettings {
            self.snapshot().thread.cli_sessions.into_iter().find(|s| s.provider == cli).unwrap().settings
        }

        /// Every switch the chat shows, as the id of its marker and the CLIs it names.
        fn markers(&self) -> Vec<(String, String)> {
            let items = self.snapshot().items.into_iter().filter(|i| i.title.as_deref() == Some("cli_switch"));
            let name = |i: &ChatItem, end: &str| i.metadata[end].as_str().unwrap().to_owned();
            items.map(|i| (i.id.clone(), name(&i, "from") + " to " + &name(&i, "to"))).collect()
        }

        /// What a client that last saw `seen` is sent, unless it would have to load the chat again.
        fn events_since(&self, seen: &ThreadSnapshot) -> Vec<HarnessEvent> {
            match self.m.replay_since(&self.id, Some(&seen.epoch), seen.seq) {
                ReplayResult::Events(events) => events,
                lost => panic!("{lost:?}"),
            }
        }

        /// What the fake `cli` wrote down, oldest first: the flags of its `launches`, the `sessions` it made, and for each
        /// turn what it was `told` and the model and effort it `ran` with. Nothing if it was never started.
        fn rows(&self, cli: Provider, kind: &str) -> Vec<String> {
            let text = fs::read_to_string(self.dir.join(format!("{}.{kind}", cli.as_str()))).unwrap_or_default();
            text.lines().map(|row| serde_json::from_str(row).unwrap()).collect()
        }
        /// What `cli` was told, turn by turn, with every handover shortened. See [`shorten`].
        fn told(&self, cli: Provider) -> Vec<String> {
            self.rows(cli, "told").into_iter().map(|told| shorten(&told).unwrap_or(told)).collect()
        }

        async fn close(self) {
            self.m.shutdown().await;
        }
    }
    impl Drop for Chat {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Every command needs an id of its own: a repeated one gets the first answer again, even if that was a refusal.
    fn uid() -> String {
        Uuid::new_v4().to_string()
    }

    fn settings(cli: Provider, model: &str, effort: &str) -> ProviderSettings {
        serde_json::from_value(json!({"provider": cli, "model": model, "effort": effort})).unwrap()
    }
    fn on_api_credits(cli: Provider) -> ProviderSettings {
        serde_json::from_value(json!({"provider": cli, "api_credit_account_id": "auto"})).unwrap()
    }

    /// The exchange a full answer belongs to: `mango` for `claude: ask-mango`, `quartz` for `claude: quartz hold`. Any other
    /// text stays as it is, so half an answer or a prompt does not pass for one.
    fn exchange(answer: &str) -> &str {
        let Some((_, prompt)) = answer.split_once(": ") else { return answer };
        prompt.strip_prefix("ask-").or_else(|| prompt.strip_suffix(" hold")).unwrap_or(answer)
    }

    /// Turns a handover into `New[mango, birch] ask-fjord`: the exchanges it tells of, each with its prompt and full answer,
    /// and then the prompt. It is `Back[...]` if the CLI had the chat before. `None` for anything else.
    fn shorten(told: &str) -> Option<String> {
        let (intro, rest) = told.split_once("\n--- earlier conversation ---\n")?;
        let (earlier, prompt) = rest.split_once("\n--- end of earlier conversation ---\n\n")?;
        let is = |start| intro.starts_with(start);
        let kind = if is("You are taking over this chat from another assistant.") {
            "New"
        } else {
            is("Another assistant carried this chat on since your last turn.").then_some("Back")?
        };
        let messages: Vec<_> = earlier.split("\n\n").collect();
        let exchanges = messages.chunks(2).map(|pair| {
            let [asked, answered] = pair else { return None };
            let (asked, answered) = (asked.strip_prefix("[User]\n")?, answered.strip_prefix("[Assistant]\n")?);
            (answered.split_once(": ")?.1 == asked).then(|| exchange(answered))
        });
        Some(format!("{kind}[{}] {prompt}", exchanges.collect::<Option<Vec<_>>>()?.join(", ")))
    }

    #[tokio::test]
    async fn a_round_trip_resumes_each_session_and_tells_each_cli_only_what_it_missed() {
        let chat = Chat::new(Claude, None).await;
        assert_eq!(chat.state(), "- | none");
        assert_eq!(chat.say("ask-mango").await, "cl-1 | none");
        assert_eq!(chat.switch(Codex, None).await, "- | Codex(-, -), Claude(cl-1, mango)");
        assert_eq!(chat.say("ask-birch").await, "cx-1 | Claude(cl-1, mango)");
        assert_eq!(chat.switch(Antigravity, None).await, "- | Codex(cx-1, birch), Claude(cl-1, mango), Antigravity(-, -)");
        assert_eq!(chat.say("ask-fjord").await, "ag-1 | Codex(cx-1, birch), Claude(cl-1, mango)");
        assert_eq!(chat.say("ask-grove").await, "ag-1 | Codex(cx-1, birch), Claude(cl-1, mango)");
        assert_eq!(chat.switch(Claude, None).await, "cl-1 | Codex(cx-1, birch), Claude(cl-1, mango), Antigravity(ag-1, grove)");
        assert_eq!(chat.say("ask-heron").await, "cl-1 | Codex(cx-1, birch), Antigravity(ag-1, grove)");
        assert_eq!(chat.say("ask-ivory").await, "cl-1 | Codex(cx-1, birch), Antigravity(ag-1, grove)");

        assert_eq!(chat.told(Claude), ["ask-mango", "Back[birch, fjord, grove] ask-heron", "ask-ivory"]);
        assert_eq!(chat.told(Codex), ["New[mango] ask-birch"]);
        assert_eq!(chat.told(Antigravity), ["New[mango, birch] ask-fjord", "ask-grove"]);
        assert_eq!(chat.rows(Claude, "launches"), ["", "--resume=cl-1"]);
        assert_eq!(chat.rows(Antigravity, "launches"), [""]);
        assert_eq!(chat.rows(Codex, "sessions"), ["cx-1"]);

        // The chat shows what was typed, without what the CLIs were told on top.
        let end = chat.snapshot();
        let shown: Vec<_> = end.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(
            shown,
            [
                "ask-mango", "claude: ask-mango", "Claude Code → OpenAI Codex",
                "ask-birch", "codex: ask-birch", "OpenAI Codex → Google Antigravity",
                "ask-fjord", "antigravity: ask-fjord", "ask-grove", "antigravity: ask-grove", "Google Antigravity → Claude Code",
                "ask-heron", "claude: ask-heron", "ask-ivory", "claude: ask-ivory",
            ]
        );
        let switches: Vec<_> = chat.markers().into_iter().map(|(_, switch)| switch).collect();
        assert_eq!(switches, ["claude to codex", "codex to antigravity", "antigravity to claude"]);

        // It is still the same chat, and the only one.
        assert_eq!((&end.thread.thread_id, &end.epoch), (&chat.id, &chat.start.epoch));
        assert_eq!(chat.m.list_threads().len(), 1);
        chat.close().await;
    }

    #[tokio::test]
    async fn a_new_model_or_effort_costs_no_session_and_is_still_set_when_the_cli_comes_back() {
        // Models the harness knows would have their effort brought in line with what they offer.
        let chat = Chat::new(Codex, Some(settings(Codex, "cx-lime", "low"))).await;
        assert_eq!(chat.say("ask-cedar").await, "cx-1 | none");
        assert_eq!(chat.set(settings(Codex, "cx-plum", "high")).await, "cx-1 | none");
        assert_eq!(chat.say("ask-daisy").await, "cx-1 | none");

        let lime = settings(Claude, "cl-lime", "low");
        assert_eq!(chat.switch(Claude, Some(lime)).await, "- | Codex(cx-1, daisy), Claude(-, -)");
        assert_eq!(chat.say("ask-elder").await, "cl-1 | Codex(cx-1, daisy)");
        assert_eq!(chat.set(settings(Claude, "cl-plum", "high")).await, "cl-1 | Codex(cx-1, daisy)");
        assert_eq!(chat.say("ask-fennel").await, "cl-1 | Codex(cx-1, daisy)");

        let lime = settings(Antigravity, "ag-lime", "low");
        assert_eq!(chat.switch(Antigravity, Some(lime)).await, "- | Codex(cx-1, daisy), Claude(cl-1, fennel), Antigravity(-, -)");
        assert_eq!(chat.say("ask-ginger").await, "ag-1 | Codex(cx-1, daisy), Claude(cl-1, fennel)");
        assert_eq!(chat.set(settings(Antigravity, "ag-plum", "high")).await, "ag-1 | Codex(cx-1, daisy), Claude(cl-1, fennel)");
        assert_eq!(chat.say("ask-hazel").await, "ag-1 | Codex(cx-1, daisy), Claude(cl-1, fennel)");

        assert_eq!(chat.switch(Codex, None).await, "cx-1 | Codex(cx-1, daisy), Claude(cl-1, fennel), Antigravity(ag-1, hazel)");
        assert_eq!(chat.snapshot().thread.settings, settings(Codex, "cx-plum", "high"));
        for (cli, model) in [(Codex, "cx-plum"), (Claude, "cl-plum"), (Antigravity, "ag-plum")] {
            assert_eq!(chat.kept(cli), settings(cli, model, "high"));
        }
        assert_eq!(chat.say("ask-juniper").await, "cx-1 | Claude(cl-1, fennel), Antigravity(ag-1, hazel)");

        assert_eq!(chat.told(Codex), ["ask-cedar", "ask-daisy", "Back[elder, fennel, ginger, hazel] ask-juniper"]);
        assert_eq!(chat.told(Claude), ["New[cedar, daisy] ask-elder", "ask-fennel"]);
        assert_eq!(chat.told(Antigravity), ["New[cedar, daisy, elder, fennel] ask-ginger", "ask-hazel"]);
        assert_eq!(chat.rows(Codex, "ran"), ["cx-lime low", "cx-plum high", "cx-plum high"]);
        assert_eq!(chat.rows(Claude, "ran"), ["cl-lime low", "cl-plum high"]);
        assert_eq!(chat.rows(Antigravity, "ran"), ["ag-lime low", "ag-plum high"]);

        // Claude takes a change while it runs. Antigravity has to be started again, in the same conversation.
        assert_eq!(chat.rows(Claude, "launches"), ["--model=cl-lime --effort=low"]);
        let relaunched = "--model=ag-plum --effort=high --conversation=ag-1";
        assert_eq!(chat.rows(Antigravity, "launches"), ["--model=ag-lime --effort=low", relaunched]);
        for (cli, session) in [(Codex, "cx-1"), (Claude, "cl-1"), (Antigravity, "ag-1")] {
            assert_eq!(chat.rows(cli, "sessions"), [session]);
        }
        chat.close().await;
    }

    #[tokio::test]
    async fn an_idle_switch_starts_no_cli_and_never_counts_an_untold_turn_as_known() {
        let chat = Chat::new(Claude, None).await;
        assert_eq!(chat.say("ask-lotus").await, "cl-1 | none");

        // Once around the CLIs without a word: the chat shows a single marker, which ends as one that went nowhere.
        let mut markers = vec![];
        for (to, state) in [
            (Codex, "- | Codex(-, -), Claude(cl-1, lotus)"),
            (Antigravity, "- | Codex(-, -), Claude(cl-1, lotus), Antigravity(-, -)"),
            (Claude, "cl-1 | Codex(-, -), Antigravity(-, -)"),
        ] {
            assert_eq!(chat.switch(to, None).await, state);
            markers.push(chat.markers());
        }
        let id = markers[0][0].0.clone();
        let one = |switch: &str| vec![(id.clone(), switch.to_owned())];
        assert_eq!(markers, [one("claude to codex"), one("claude to antigravity"), one("claude to claude")]);
        assert_eq!(chat.say("ask-maple").await, "cl-1 | Codex(-, -), Antigravity(-, -)");
        assert_eq!(chat.rows(Claude, "launches"), ["", "--resume=cl-1"]);
        assert!(chat.rows(Codex, "launches").is_empty());

        // Claude comes back and leaves again before it is told of Codex's turn, so it still knows the chat up to `maple` only.
        assert_eq!(chat.switch(Codex, None).await, "- | Codex(-, -), Claude(cl-1, maple), Antigravity(-, -)");
        assert_eq!(chat.say("ask-nectar").await, "cx-1 | Claude(cl-1, maple), Antigravity(-, -)");
        assert_eq!(chat.switch(Claude, None).await, "cl-1 | Codex(cx-1, nectar), Claude(cl-1, maple), Antigravity(-, -)");
        assert_eq!(chat.switch(Antigravity, None).await, "- | Codex(cx-1, nectar), Claude(cl-1, maple), Antigravity(-, -)");
        assert_eq!(chat.switch(Claude, None).await, "cl-1 | Codex(cx-1, nectar), Claude(cl-1, maple), Antigravity(-, -)");
        assert_eq!(chat.say("ask-olive").await, "cl-1 | Codex(cx-1, nectar), Antigravity(-, -)");

        assert_eq!(chat.told(Claude), ["ask-lotus", "ask-maple", "Back[nectar] ask-olive"]);
        assert_eq!(chat.told(Codex), ["New[lotus, maple] ask-nectar"]);
        assert_eq!(chat.rows(Claude, "launches"), ["", "--resume=cl-1", "--resume=cl-1"]);
        assert!(chat.rows(Antigravity, "launches").is_empty());
        chat.close().await;

        // In a chat where nothing was said yet there is nothing to keep, to show or to hand over.
        let chat = Chat::new(Codex, None).await;
        assert_eq!(chat.state(), "cx-1 | none");
        assert_eq!(chat.switch(Claude, None).await, "- | Codex(-, -)");
        assert_eq!(chat.say("ask-poppy").await, "cl-1 | Codex(-, -)");
        assert_eq!(chat.snapshot().thread.thread_id, "cx-1");
        assert!(chat.markers().is_empty());
        assert_eq!(chat.told(Claude), ["ask-poppy"]);
        chat.close().await;
    }

    #[tokio::test]
    async fn a_running_turn_refuses_every_switch_and_ends_as_if_nobody_had_asked() {
        let chat = Chat::new(Claude, None).await;
        for (prompt, others, state, next) in [
            ("quartz hold", [Codex, Antigravity], "cl-1 | none", Codex),
            ("saffron hold", [Claude, Antigravity], "cx-1 | Claude(cl-1, quartz)", Antigravity),
            ("tulip hold", [Claude, Codex], "ag-1 | Codex(cx-1, saffron), Claude(cl-1, quartz)", Claude),
        ] {
            let open = chat.hold(prompt).await;
            for other in others {
                assert_eq!(chat.refused(other, None).await, "turn_active");
            }
            let done = chat.release().await;
            assert_eq!(chat.state(), state);
            assert_eq!((&done.thread.last_error, &done.thread.interrupted_reason), (&None, &None));

            let turn = open.thread.active_turn_id.clone();
            let said: Vec<_> = done.items.iter().filter(|i| i.turn_id == turn).map(|i| i.text.as_str()).collect();
            assert_eq!(said, [prompt, &format!("{}: {prompt}", done.thread.provider.as_str())]);
            let mut ends: Vec<_> = chat.events_since(&open).into_iter().map(|e| e.payload).collect();
            ends.retain(|p| matches!(p, Payload::TurnCompleted { .. }));
            assert_eq!(ends, [Payload::TurnCompleted { turn_id: turn.unwrap(), status: "completed".into(), error: None }]);
            chat.switch(next, None).await;
        }
        assert_eq!(chat.say("ask-umbra").await, "cl-1 | Codex(cx-1, saffron), Antigravity(ag-1, tulip)");

        assert_eq!(chat.told(Claude), ["quartz hold", "Back[saffron, tulip] ask-umbra"]);
        assert_eq!(chat.told(Codex), ["New[quartz] saffron hold"]);
        assert_eq!(chat.told(Antigravity), ["New[quartz, saffron] tulip hold"]);
        assert_eq!(chat.rows(Claude, "launches"), ["", "--resume=cl-1"]);
        assert_eq!(chat.rows(Antigravity, "launches"), [""]);
        assert_eq!(chat.rows(Codex, "sessions"), ["cx-1"]);
        chat.close().await;
    }

    #[tokio::test]
    async fn api_credits_are_never_switched_on_or_kept_by_a_switch() {
        const REFUSAL: &str = "unsupported_in_api_mode";
        let chat = Chat::new(Claude, None).await;
        assert_eq!(chat.say("ask-umber").await, "cl-1 | none");
        for cli in [Codex, Antigravity] {
            assert_eq!(chat.refused(cli, Some(on_api_credits(cli))).await, REFUSAL);
        }
        assert_eq!(chat.say("ask-violet").await, "cl-1 | none");
        let mut same = on_api_credits(Codex);
        same.clear_api_credit_account();
        assert_eq!(chat.switch(Codex, Some(same)).await, "- | Codex(-, -), Claude(cl-1, violet)");
        assert_eq!(chat.say("ask-walnut").await, "cx-1 | Claude(cl-1, violet)");
        assert_eq!(chat.refused(Claude, Some(on_api_credits(Claude))).await, REFUSAL);

        // Turned on by themselves they leave the session alone, and what Claude missed is still waiting for it.
        assert_eq!(chat.switch(Claude, None).await, "cl-1 | Codex(cx-1, walnut), Claude(cl-1, violet)");
        assert_eq!(chat.set(on_api_credits(Claude)).await, "cl-1 | Codex(cx-1, walnut), Claude(cl-1, violet)");
        assert_eq!(chat.say("ask-xenon").await, "cl-1 | Codex(cx-1, walnut)");

        // They end when the chat leaves Claude. An ordinary launch revokes too, so only what this switch adds counts.
        let before = chat.revoked.load(Ordering::Relaxed);
        assert_eq!(chat.switch(Codex, None).await, "cx-1 | Codex(cx-1, walnut), Claude(cl-1, xenon)");
        assert!(chat.revoked.load(Ordering::Relaxed) > before);
        assert_eq!(chat.kept(Claude).api_credit_account_id(), None);
        assert_eq!(chat.switch(Claude, None).await, "cl-1 | Codex(cx-1, walnut)");
        assert_eq!(chat.say("ask-yarrow").await, "cl-1 | Codex(cx-1, walnut)");

        assert_eq!(chat.told(Claude), ["ask-umber", "ask-violet", "Back[walnut] ask-xenon", "ask-yarrow"]);
        assert_eq!(chat.told(Codex), ["New[umber, violet] ask-walnut"]);
        let paid = "ANTHROPIC_API_KEY=fake-key --resume=cl-1";
        assert_eq!(chat.rows(Claude, "launches"), ["", paid, "--resume=cl-1"]);
        chat.close().await;
    }

    /// Plays whichever CLI it is started as.
    const SCRIPT: &str = r#"#!/usr/bin/python3
import json, os, sys, threading, time
from pathlib import Path

# The name it is started by says which CLI to play. What it writes down goes into the folder it was started from.
root, cli = Path(__file__).parent, Path(__file__).name

def emit(**frame):
    sys.stdout.write(json.dumps(frame) + '\n')
    sys.stdout.flush()
def rows(kind):
    f = root / f'{cli}.{kind}'
    return [json.loads(line) for line in f.read_text().splitlines()] if f.exists() else []
def add(kind, row):
    with (root / f'{cli}.{kind}').open('a') as f:
        f.write(json.dumps(row) + '\n')
def flag(name):
    return next((a.split('=', 1)[1] for a in sys.argv if a.startswith(name + '=')), None)

# Sessions outlive the process that made them. One that was never made cannot be resumed.
def made(prefix):
    session = f'{prefix}-{len(rows("sessions")) + 1}'
    add('sessions', session)
    return session
def resumed(name):
    session = flag(name)
    if session and session not in rows('sessions'): sys.exit(f'No conversation found with session ID: {session}')
    return session

# Writes a turn down. Returns an id for it and its answer, which is the name of the CLI and the prompt as it was typed.
def turn(text, model, effort):
    add('told', text)
    add('ran', f'{model} {effort}')
    return f'{cli}-{len(rows("told"))}', f'{cli}: {text.splitlines()[-1]}'
# Ends the turn, but if the prompt ends in `hold`, only once the test creates `release`. Requests are answered meanwhile.
def finish(text, end):
    def wait():
        while not (root / 'release').exists(): time.sleep(0.005)
        (root / 'release').unlink()
        end()
    if text.endswith('hold'): threading.Thread(target=wait, daemon=True).start()
    else: end()

def codex():
    loaded = {}  # the threads this process has open, and what each runs with
    def note(method, session, **params):
        emit(method=method, params=dict(threadId=session, **params))
    def begin(rid, session, p):
        model, effort = loaded[session]
        loaded[session] = model, effort = p.get('model') or model, p.get('effort') or effort
        text = p['input'][0]['text']
        key, answer = turn(text, model, effort)
        emit(id=rid, result=dict(turn=dict(id=key)))
        note('turn/started', session, turn=dict(id=key))
        note('item/completed', session, turnId=key, item=dict(id=f'{key}-user', type='userMessage', content=p['input']))
        note('item/agentMessage/delta', session, turnId=key, itemId=f'{key}-answer', delta=f'{cli}: ')
        def end():
            note('item/completed', session, turnId=key, item=dict(id=f'{key}-answer', type='agentMessage', text=answer))
            note('turn/completed', session, turn=dict(id=key, status='completed'))
        finish(text, end)
    for r in map(json.loads, sys.stdin):
        if 'id' not in r: continue  # a notification such as `initialized`
        rid, method, p, reply = r['id'], r['method'], r.get('params') or {}, {}
        session = p.get('threadId')
        if method == 'thread/start':
            # The harness may use a throwaway thread to ask for defaults. That is no session.
            session = f'temp-{rid}' if p.get('ephemeral') else made('cx')
        elif method == 'thread/resume' and session not in rows('sessions') or method == 'turn/start' and session not in loaded:
            emit(id=rid, error=dict(code=-32600, message=f'thread not found: {session}'))
            continue
        if method == 'turn/start':
            begin(rid, session, p)
            continue
        if method in ('thread/start', 'thread/resume'):
            loaded[session] = p.get('model') or 'cx-default', (p.get('config') or {}).get('model_reasoning_effort')
            reply = dict(thread=dict(id=session), model=loaded[session][0])
        elif method == 'thread/unsubscribe':
            loaded.pop(session, None)
        emit(id=rid, result=reply)

def claude():
    session, model, effort = resumed('--resume'), flag('--model') or 'cl-default', flag('--effort')
    def begin(text):
        key, answer = turn(text, model, effort)
        message = dict(id=key, model=model)
        emit(type='system', subtype='init', session_id=session, model=model)
        for event in (
            dict(type='message_start', message=message),
            dict(type='content_block_start', index=0, content_block=dict(type='text', text='')),
            dict(type='content_block_delta', index=0, delta=dict(type='text_delta', text=f'{cli}: ')),
        ): emit(type='stream_event', event=event)
        def end():
            emit(type='assistant', message=dict(message, content=[dict(type='text', text=answer)]))
            emit(type='result', subtype='success', is_error=False, result=answer)
        finish(text, end)
    for r in map(json.loads, sys.stdin):
        if r['type'] == 'user':
            session = session or made('cl')  # like the real one, it has no session until something is said
            begin(r['message']['content'][-1]['text'])
        elif r['type'] == 'control_request':
            ask, reply = r['request'], {}
            if ask['subtype'] == 'set_model':
                model = ask.get('model') or 'cl-default'
                reply = dict(model=model)
            elif ask['subtype'] == 'apply_flag_settings':
                effort = ask['settings'].get('effortLevel', effort)
            emit(type='control_response', response=dict(subtype='success', request_id=r['request_id'], response=reply))

def antigravity():
    session, model, effort = resumed('--conversation') or made('ag'), flag('--model') or 'ag-default', flag('--effort')
    emit(event='init', conversation_id=session, init=dict(model=model))
    def step(delta):
        emit(event='step_update', step_update=dict(step_index=0, step_type='agent_response', text_delta=delta))
    def begin(text):
        answer = turn(text, model, effort)[1]
        step(f'{cli}: ')
        def end():
            step(answer[len(f'{cli}: '):])
            emit(event='result', result=dict(status='success', response=answer))
        finish(text, end)
    for r in map(json.loads, sys.stdin):
        if r.get('event') == 'user': begin(r['message']['content'])

play = dict(codex=codex, claude=claude, antigravity=antigravity).get(cli)
if play and sys.argv[1:] not in (['--version'], ['models']):  # those only ask what is installed
    flags = [a for a in sys.argv if a.startswith(('--model=', '--effort=', '--resume=', '--conversation='))]
    # The harness clears the key for Claude alone, so with the others it could be the real one of whoever runs the tests.
    if cli == 'claude' and 'ANTHROPIC_API_KEY' in os.environ:
        flags.insert(0, 'ANTHROPIC_API_KEY=' + os.environ['ANTHROPIC_API_KEY'])
    add('launches', ' '.join(flags))
    play()
"#;
}
