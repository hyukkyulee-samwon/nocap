//! Offline Rust 1.101 contracts and end-to-end checks of the shared chat reducers.
//! Fixed seeds make runs replayable. Even a failing case must stay in memory.

use proptest::prelude::*;
use proptest::test_runner::{RngAlgorithm, RngSeed};
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

fn cases() -> ProptestConfig {
    ProptestConfig {
        rng_seed: RngSeed::Fixed(0x1010_2024_5eed),
        rng_algorithm: RngAlgorithm::ChaCha,
        failure_persistence: None,
        fork: false,
        timeout: 0,
        ..ProptestConfig::with_cases(96)
    }
}

fn poll_ready<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected an immediately ready future"),
    }
}

mod toolchain {
    use std::{env, path::Path, process::Command};

    #[test]
    fn rustc_and_cargo_meet_the_version_floor() {
        for tool in ["rustc", "cargo"] {
            let result = Command::new(tool)
                .arg("--version")
                .env("CARGO_BUILD_JOBS", "4")
                .env("CARGO_NET_OFFLINE", "true")
                .output()
                .unwrap();
            assert!(result.status.success(), "{tool} --version failed");
            let banner = std::str::from_utf8(&result.stdout).unwrap();
            let mut words = banner.split_whitespace();
            assert_eq!(words.next(), Some(tool));
            let version = words.next().unwrap().split(['-', '+']).next().unwrap();
            let mut components = version.split('.').map(|s| s.parse::<u32>().unwrap());
            let triple = (
                components.next().unwrap(),
                components.next().unwrap(),
                components.next().unwrap(),
            );
            assert_eq!(components.next(), None);
            assert!(triple >= (1, 101, 0), "{banner}");
        }
    }

    #[test]
    fn build_script_outputs_are_available_without_runtime_out_dir() {
        assert_ne!(
            env::var_os("OUT_DIR").as_deref(),
            Some(Path::new(env!("OUT_DIR")).as_os_str())
        );
        assert!(Path::new(env!("OUT_DIR")).is_absolute());
        let repo_dir = env!("NOCAP_BUILD_REPO_DIR");
        assert!(repo_dir.is_empty() || repo_dir == env!("CARGO_MANIFEST_DIR"));
        let sha = env!("NOCAP_GIT_SHA");
        assert!(sha == "unknown" || (sha.len() >= 7 && sha.bytes().all(|b| b.is_ascii_hexdigit())));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn isolated_macos_packaging_self_test() {
        // The script owns and removes its disposable fixture. Its exported stubs
        // replace the build, signing, keychain and application-control commands,
        // and must ignore caller-inherited Cargo target/build cache overrides.
        let result = Command::new("/bin/bash")
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .args(["macos/build-app.sh", "--self-test"])
            .env_clear()
            .env("HOME", "/var/empty")
            .env("TMPDIR", env::temp_dir())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("CARGO_TARGET_DIR", "/var/empty/nonexistent-cargo-cache")
            .env("CARGO_BUILD_TARGET", "x86_64-unknown-none")
            .env("CARGO_BUILD_JOBS", "4")
            .env("CARGO_NET_OFFLINE", "true")
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(0),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("Done! Built:"));
    }
}

mod optimization {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct Score {
        fingerprint: u64,
        remaining: [u32; 2],
        urgency: u64,
        denied: usize,
    }

    // Expand the entire hot loop three times. A shared helper would only test
    // the code generation of three trivial calls into the same implementation.
    macro_rules! quota_machine {
        ($name:ident, $mode:ident) => {
            #[optimize($mode)]
            fn $name(seed: u64, events: &[(u16, u16, bool)]) -> Score {
                #[optimize($mode)]
                fn mix(state: u64, word: u64) -> u64 {
                    (state ^ word)
                        .rotate_left(17)
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                }

                #[inline]
                async fn score(units: u32, seconds_left: u32) -> u64 {
                    (u64::from(units) << 24) / u64::from(seconds_left)
                }

                // Rust rejects #[inline] and #[optimize(none)] on the same item.
                #[optimize($mode)]
                async fn pressure(left: [u32; 2], until_reset: [u32; 2]) -> u64 {
                    let short = score(left[0], until_reset[0]).await;
                    let weekly = score(left[1], until_reset[1]).await;
                    short.max(weekly)
                }

                let capacities = [10_000, 100_000];
                let windows = [18_000, 604_800];
                let mut elapsed = [0; 2];
                let mut state = Score {
                    fingerprint: seed,
                    remaining: capacities,
                    urgency: 0,
                    denied: 0,
                };
                for &(seconds, requested, reset) in events {
                    let cost = u32::from(requested);
                    let mut advance = |i: usize| {
                        elapsed[i] += u32::from(seconds);
                        if reset || elapsed[i] >= windows[i] {
                            state.remaining[i] = capacities[i];
                            elapsed[i] = if reset { 0 } else { elapsed[i] % windows[i] };
                        }
                    };
                    advance(0);
                    advance(1);
                    if state.remaining.iter().all(|&left| left >= cost) {
                        state.remaining.iter_mut().for_each(|left| *left -= cost);
                    } else {
                        state.denied += 1;
                    }
                    let until_reset = std::array::from_fn(|i| windows[i] - elapsed[i]);
                    state.urgency = poll_ready(pressure(state.remaining, until_reset));
                    let input =
                        (u64::from(seconds) << 32) | (u64::from(reset) << 16) | u64::from(cost);
                    state.fingerprint = mix(mix(state.fingerprint, input), state.urgency);
                }
                state
            }
        };
    }

    quota_machine!(speed, speed);
    quota_machine!(size, size);
    quota_machine!(none, none);

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn identical_quota_transitions_across_optimization_modes(
            seed in any::<u64>(),
            events in prop::collection::vec(
                (any::<u16>(), prop_oneof![any::<u16>(), 0..=10_000u16], 0..16u8)
                    .prop_map(|(time, cost, flag)| (time, cost, flag == 0)),
                0..128
            )
        ) {
            let reference = none(seed, &events);
            prop_assert_eq!(&speed(seed, &events), &reference);
            prop_assert_eq!(size(seed, &events), reference);
        }
    }
}

mod byte_streams {
    use super::*;
    use std::ffi::CStr;

    fn check_split(input: &[u8], delimiter: u8) {
        let matches = |&byte: &u8| byte == delimiter;
        let halves = |i: usize| (&input[..i], &input[i + 1..]);
        let first = input.split_once(matches);
        let last = input.rsplit_once(matches);
        assert_eq!(first, input.iter().position(matches).map(halves));
        assert_eq!(last, input.iter().rposition(matches).map(halves));
        if let Some((head, _)) = first {
            assert!(!head.contains(&delimiter));
        }
        if let Some((_, tail)) = last {
            assert!(!tail.contains(&delimiter));
        }
        for (head, tail) in [first, last].into_iter().flatten() {
            assert_eq!([head, &[delimiter], tail].concat(), input);
            assert_eq!(head.as_ptr(), input.as_ptr());
            assert_eq!(tail.as_ptr(), input[head.len() + 1..].as_ptr());
        }
    }

    #[test]
    fn delimiter_boundaries() {
        for input in [b"".as_slice(), b"abc", b":a", b"a:", b"a::b", b":", b"::::"] {
            check_split(input, b':');
        }
    }

    fn sse_field<'a>(frame: &mut &'a [u8], expected: &str) -> &'a str {
        let (line, rest) = frame.split_once(|&b| b == b'\n').unwrap();
        *frame = rest;
        let (name, value) = line.trim_suffix(b"\r").split_once(|&b| b == b':').unwrap();
        assert_eq!(name, expected.as_bytes());
        let value = value.trim_prefix(b" ");
        let text = std::str::from_utf8(line).unwrap().trim_suffix('\r');
        let (key, content) = text.split_once(':').unwrap();
        assert_eq!(key, expected);
        let content = content.trim_prefix(' ');
        assert_eq!(value, content.as_bytes());
        content
    }

    // One reverse search, constant extra space. The search visits only the
    // final record and its separator, regardless of the number of old records.
    fn last_record(stream: &[u8]) -> &[u8] {
        let body = stream.trim_suffix(b"\n");
        body.rsplit_once(|&b| b == b'\n')
            .map_or(body, |(_, line)| line)
            .trim_suffix(b"\r")
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn first_and_last_match_positions_and_reconstruct(
            input in prop::collection::vec(any::<u8>(), 0..384),
            delimiter in any::<u8>(),
            cut in any::<usize>(),
        ) {
            check_split(&input, delimiter);
            let (left, right) = input.split_at(cut % (input.len() + 1));
            check_split(&[left, &[delimiter, delimiter], right].concat(), delimiter);
            let buffer = [input.as_slice(), b"\0padding"].concat();
            let (c_bytes, rest) = buffer.split_once(|&b| b == 0).unwrap();
            prop_assert_eq!(c_bytes, CStr::from_bytes_until_nul(&buffer).unwrap().to_bytes());
            prop_assert_eq!([c_bytes, b"\0", rest].concat(), buffer);
        }

        #[test]
        fn sse_headers_and_jsonl_records(
            records in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..48), 1..9),
            trailing_newline in any::<bool>(),
        ) {
            for eol in ["\n", "\r\n"] {
                let mut stream = Vec::new();
                for (n, bytes) in records.iter().enumerate() {
                    let json = serde_json::json!({"데이터:🚀": bytes}).to_string();
                    let frame = format!("event: update{eol}data: {json}{eol}{eol}");
                    let mut remaining = frame.as_bytes();
                    prop_assert_eq!(sse_field(&mut remaining, "event"), "update");
                    prop_assert_eq!(sse_field(&mut remaining, "data"), &json);
                    prop_assert_eq!(remaining, eol.as_bytes());

                    if n > 0 {
                        stream.extend_from_slice(eol.as_bytes());
                    }
                    stream.extend_from_slice(json.as_bytes());
                    let last = last_record(&stream);
                    prop_assert_eq!(last, json.as_bytes());
                    prop_assert_eq!(last.as_ptr(), stream[stream.len() - json.len()..].as_ptr());
                }
                if trailing_newline {
                    stream.extend_from_slice(eol.as_bytes());
                }
                let decode = |line: &[u8]| {
                    let value: serde_json::Value = serde_json::from_slice(line).unwrap();
                    serde_json::from_value::<Vec<u8>>(value["데이터:🚀"].clone()).unwrap()
                };
                prop_assert_eq!(&decode(last_record(&stream)), records.last().unwrap());
                let mut rest = stream.as_slice();
                for expected in &records {
                    let (head, tail) = rest.split_once(|&b| b == b'\n').unwrap_or((rest, &[]));
                    prop_assert_eq!(&decode(head.trim_suffix(b"\r")), expected);
                    rest = tail;
                }
                prop_assert!(rest.is_empty());
            }
        }
    }
}

mod removal {
    use super::*;
    use std::collections::VecDeque;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    };

    struct Tracked {
        // The serial distinguishes two notifications with identical payloads.
        payload: (usize, String),
        live: Arc<AtomicUsize>,
    }

    impl Drop for Tracked {
        fn drop(&mut self) {
            assert_ne!(self.live.fetch_sub(1, SeqCst), 0);
        }
    }

    fn check_remove(values: &[u32], index: usize) {
        let live = Arc::new(AtomicUsize::new(0));
        let mut expected: Vec<_> = values.iter().map(u32::to_string).enumerate().collect();
        let mut actual: Vec<_> = expected
            .iter()
            .cloned()
            .map(|payload| {
                live.fetch_add(1, SeqCst);
                Tracked {
                    payload,
                    live: Arc::clone(&live),
                }
            })
            .collect();
        let allocation = (actual.as_ptr(), actual.capacity());
        let removed = actual.try_remove(index);
        assert_eq!(live.load(SeqCst), values.len());
        if index < values.len() {
            let removed = removed.expect("valid index");
            assert_eq!(removed.payload, expected.remove(index));
            assert_eq!(actual.len(), values.len() - 1);
            drop(removed);
        } else {
            assert!(removed.is_none());
            assert_eq!(actual.len(), values.len());
            assert_eq!((actual.as_ptr(), actual.capacity()), allocation);
            let mut control = expected.clone();
            assert!(catch_unwind(AssertUnwindSafe(|| control.remove(index))).is_err());
            assert_eq!(control, expected);
        }
        assert_eq!(live.load(SeqCst), actual.len());
        assert!(actual.iter().map(|item| &item.payload).eq(&expected));
        drop(actual);
        assert_eq!(live.load(SeqCst), 0);
        assert_eq!(Arc::strong_count(&live), 1);
    }

    #[test]
    fn empty_singleton_and_max_index() {
        for values in [&[][..], &[42], &[1, 1, 1]] {
            for index in [0, values.len().saturating_sub(1), values.len(), usize::MAX] {
                check_remove(values, index);
            }
        }
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn ownership_and_stable_order(
            (values, index) in prop::collection::vec(any::<u32>(), 0..65)
                .prop_flat_map(|values| {
                    let len = values.len();
                    (Just(values), prop_oneof![8 => 0..=2 * len, 1 => Just(usize::MAX), 1 => Just(len)])
                })
        ) {
            check_remove(&values, index);
        }

        #[test]
        fn bounded_notification_queue_matches_deque(
            capacity in 0..17usize,
            actions in prop::collection::vec((any::<u16>(), 0..24usize, any::<bool>()), 20..128)
        ) {
            let mut queue = Vec::new();
            let mut model = VecDeque::new();
            for (payload, index, dismiss) in actions {
                if dismiss {
                    prop_assert_eq!(queue.try_remove(index), model.remove(index));
                } else {
                    queue.push(payload);
                    model.push_back(payload);
                    if queue.len() > capacity {
                        prop_assert_eq!(queue.try_remove(0), model.pop_front());
                    }
                }
                prop_assert!(queue.len() <= capacity);
                prop_assert!(queue.iter().eq(&model));
            }
        }
    }
}

// Count allocations on the calling thread only. Other libtest workers can
// allocate concurrently. The const, destructor-free TLS cell needs no heap.
mod allocation {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static CALLS: Cell<usize> = const { Cell::new(0) };
    }

    struct CountedSystem;

    #[global_allocator]
    static ALLOCATOR: CountedSystem = CountedSystem;

    fn record() {
        let _ = CALLS.try_with(|calls| calls.set(calls.get().wrapping_add(1)));
    }

    // SAFETY: the counter never dereferences allocations or unwinds. Every
    // pointer and layout is passed unchanged to the same system allocator.
    unsafe impl GlobalAlloc for CountedSystem {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            record();
            // SAFETY: the caller supplied a valid allocation layout.
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            record();
            // SAFETY: same layout and zero-initialization contract.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            record();
            // SAFETY: the pointer came from System and the caller supplies its layout.
            unsafe { System.realloc(ptr, layout, size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: the original System pointer and layout are forwarded together.
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    pub fn without_allocating<T>(work: impl FnOnce() -> T) -> T {
        let before = CALLS.get();
        let result = work();
        assert_eq!(CALLS.get(), before, "unexpected heap allocation");
        result
    }

    #[test]
    fn observes_a_heap_allocation() {
        let before = CALLS.get();
        let value = std::hint::black_box(Box::new(42u64));
        assert!(CALLS.get() > before);
        assert_eq!(*value, 42);
    }
}

mod unicode {
    use super::{allocation::without_allocating, *};
    use std::iter::FusedIterator;
    use std::string::IntoChars;

    fn mixed_text() -> impl Strategy<Value = String> {
        let scalar = prop_oneof![
            prop::char::range(' ', '~'),
            prop::char::range('가', '힣'),
            prop::char::range('ㄱ', 'ㅎ'),
            prop::char::range('一', '龥'),
            any::<char>(),
        ]
        .prop_map(|ch| ch.to_string());
        prop::collection::vec(
            prop_oneof![
                6 => scalar,
                1 => Just("🦀".to_owned()),
                1 => Just("🚀".to_owned()),
                1 => Just("👨‍👩‍👧‍👦".to_owned()),
            ],
            0..48,
        )
        .prop_map(|fragments| fragments.concat())
    }

    fn check_chars(text: String, directions: &[bool]) {
        fn traits<T: Clone + std::fmt::Debug + DoubleEndedIterator<Item = char> + FusedIterator>() {
        }
        traits::<IntoChars>();
        let original = text.clone();
        let (ptr, len) = (text.as_ptr(), text.len());
        let mut chars = without_allocating(|| text.into_chars());
        assert_eq!(chars.as_str().as_ptr(), ptr);
        assert_eq!(chars.clone().collect::<String>(), original);
        let mut prefix = String::with_capacity(len);
        let mut suffix = Vec::new();
        let (mut front, mut back) = (0, len);
        let mut count = original.chars().count();
        for &from_back in directions.iter().cycle() {
            let rest = chars.as_str();
            assert!(front <= back && back <= len);
            assert_eq!(rest, &original[front..back]);
            assert_eq!(rest.as_ptr(), ptr.wrapping_add(front));
            assert_eq!(rest.as_bytes().as_ptr_range().end, ptr.wrapping_add(back));
            // Only the `Iterator` contract. The estimates themselves belong to std.
            let (lower, upper) = chars.size_hint();
            assert!(lower <= count, "{lower} > {count}");
            assert!(upper.is_none_or(|upper| count <= upper), "{count} > {upper:?}");
            if count == 0 {
                break;
            }
            if from_back {
                let ch = without_allocating(|| chars.next_back()).unwrap();
                back -= ch.len_utf8();
                suffix.push(ch);
            } else {
                let ch = without_allocating(|| chars.next()).unwrap();
                front += ch.len_utf8();
                prefix.push(ch);
            }
            count -= 1;
        }
        assert_eq!(chars.next(), None);
        assert_eq!(chars.next_back(), None);
        assert_eq!(chars.next(), None);
        prefix.extend(suffix.into_iter().rev());
        assert_eq!(prefix, original);
    }

    #[test]
    fn empty_and_mixed_width_boundary_cases() {
        for text in ["", "\0", "A가ㄱ漢🦀🚀👨‍👩‍👧‍👦e\u{301}"] {
            for directions in [&[true][..], &[false], &[true, false]] {
                check_chars(text.to_owned(), directions);
            }
        }
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn consuming_chars_reuses_the_original_buffer(
            (text, directions) in mixed_text().prop_flat_map(|text| {
                let steps = text.chars().count().max(1);
                (Just(text), prop::collection::vec(any::<bool>(), steps))
            })
        ) {
            check_chars(text, &directions);
        }
    }
}

mod formatting {
    use super::{allocation::without_allocating, *};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::ffi::CStr;
    use std::fmt::{self, Write};

    struct StackBuffer<const N: usize> {
        bytes: [u8; N],
        len: usize,
    }

    impl<const N: usize> StackBuffer<N> {
        fn new() -> Self {
            Self {
                bytes: [0; N],
                len: 0,
            }
        }

        fn contents(&self) -> &[u8] {
            &self.bytes[..self.len]
        }
    }

    impl<const N: usize> Write for StackBuffer<N> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
            self.bytes
                .get_mut(self.len..end)
                .ok_or(fmt::Error)?
                .copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    fn check_display(bytes: &[u8]) {
        let terminated = [bytes, b"\0"].concat();
        let cstr = CStr::from_bytes_with_nul(&terminated).unwrap();
        assert_eq!(format!("{}", cstr.display()), cstr.to_string_lossy());
        // At most three bytes (one replacement scalar) per invalid input byte.
        let mut out = StackBuffer::<1024>::new();
        without_allocating(|| write!(out, "{}", cstr.display())).unwrap();
        assert_eq!(out.contents(), String::from_utf8_lossy(bytes).as_bytes());
    }

    #[test]
    fn invalid_sequences_and_valid_neighbors() {
        for bytes in [
            b"".as_slice(),
            "ASCII/한글".as_bytes(),
            b"\x80\xff",
            b"\xc0\xaf",
            b"\xe0\x80\x80",
            b"\xed\xa0\x80",
            b"\xf4\x90\x80\x80",
            b"\xe2\x82",
            b"\xf0\x9f\xa6",
        ] {
            check_display(bytes);
            check_display(&["한".as_bytes(), bytes, "A🚀".as_bytes()].concat());
        }
    }

    struct Auth {
        scheme: &'static str,
        token: String,
    }

    impl fmt::Debug for Auth {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Auth")
                .field("scheme", &self.scheme)
                .field_with("token", |f| {
                    // These synthetic tokens use the URL-safe base64 alphabet.
                    write!(
                        f,
                        "<masked {}… bytes={}>",
                        &self.token[..3],
                        self.token.len()
                    )
                })
                .finish()
        }
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn c_string_lossy_display_has_no_temporary_allocation(
            bytes in prop::collection::vec(1..=255u8, 0..=256),
            invalid in prop::collection::vec(0x80..=0xffu8, 1..48),
        ) {
            check_display(&bytes);
            check_display(&[b"ok/".as_slice(), &invalid, "한글".as_bytes(), &bytes, b"\xf0\x9f"].concat());
        }

        #[test]
        fn debug_masks_tokens_in_compact_and_pretty_output(
            entropy in prop::collection::vec(any::<u8>(), 6..=96)
        ) {
            let auth = Auth { scheme: "Bearer", token: URL_SAFE_NO_PAD.encode(entropy) };
            let token = &auth.token;
            prop_assert!(token.len() >= 8);
            let mask = format!("<masked {}… bytes={}>", &token[..3], token.len());
            for pretty in [false, true] {
                let expected = if pretty {
                    format!("Auth {{\n    scheme: \"Bearer\",\n    token: {mask},\n}}")
                } else {
                    format!("Auth {{ scheme: \"Bearer\", token: {mask} }}")
                };
                let mut out = StackBuffer::<160>::new();
                without_allocating(|| if pretty {
                    write!(out, "{auth:#?}")
                } else {
                    write!(out, "{auth:?}")
                }).unwrap();
                let rendered = std::str::from_utf8(out.contents()).unwrap();
                prop_assert!(!rendered.contains(token));
                prop_assert_eq!(rendered, expected);
            }
        }
    }
}

mod sync_view {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::sync::{Barrier, SyncView, mpsc};
    use std::thread;

    struct Composite {
        revision: SyncView<u64>,
        provider: &'static str,
        total: SyncView<Cell<u64>>,
        log: SyncView<RefCell<Vec<String>>>,
        inbox: SyncView<mpsc::Receiver<u64>>,
    }

    fn composite(initial: u64) -> (mpsc::Sender<u64>, Composite) {
        let (tx, rx) = mpsc::channel();
        (
            tx,
            Composite {
                revision: SyncView::new(7),
                provider: "offline",
                total: SyncView::new(Cell::new(initial)),
                log: SyncView::new(RefCell::new(Vec::new())),
                inbox: SyncView::new(rx),
            },
        )
    }

    fn require_send_sync<T: Send + Sync>(_: &T) {}

    #[test]
    fn shared_metadata_and_exclusive_pinned_projections() {
        let (_tx, data) = composite(41);
        require_send_sync(&data);
        let shared = &data;
        let start = Barrier::new(8);
        thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    // Passing the entire reference prevents disjoint captures
                    // from silently testing just the Sync fields.
                    require_send_sync(shared);
                    start.wait();
                    assert_eq!(shared.provider, "offline");
                    assert_eq!(*shared.revision.as_ref(), 7);
                    assert_eq!(*Pin::new(&shared.revision).as_pin_ref(), 7);
                });
            }
        });

        let mut raw = data.total.into_inner();
        let mut view = SyncView::from_pin_mut(Pin::new(&mut raw));
        require_send_sync(&view);
        view.as_mut().as_pin_mut().get_mut().set(42);
        assert_eq!(raw.into_inner(), 42);
    }

    #[test]
    fn sync_future_delegates_pending_and_ready_polls() {
        fn sync_future<F: Future<Output = u64> + Send + Sync>(_: &F) {}
        let counter = Cell::new(40u64);
        let future = async move {
            std::future::poll_fn(move |cx| {
                counter.set(counter.get() + 1);
                if counter.get() == 41 {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(counter.get())
                }
            })
            .await
        };
        let wrapped = SyncView::new(future);
        sync_future(&wrapped);
        let mut wrapped = pin!(wrapped);
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(wrapped.as_mut().poll(&mut cx), Poll::Pending);
        assert_eq!(wrapped.as_mut().poll(&mut cx), Poll::Ready(42));
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn exclusive_projections_follow_channel_and_log_state(
            initial in any::<u64>(),
            transitions in prop::collection::vec((any::<u64>(), 0..4u8), 1..80)
        ) {
            let (tx, mut data) = composite(initial);
            let mut raw_cell = Cell::new(initial);
            let mut pending = VecDeque::new();
            let mut log = Vec::new();
            let mut expected = initial;
            for (value, op) in transitions {
                match op {
                    0 | 1 => {
                        tx.send(value).unwrap();
                        pending.push_back(value);
                    }
                    2 => {
                        let received = data.inbox.as_mut().try_recv().ok();
                        prop_assert_eq!(received, pending.pop_front());
                        if let Some(amount) = received {
                            let total = data.total.as_mut();
                            total.set(total.get().wrapping_add(amount));
                            data.log.as_mut().get_mut().push(total.get().to_string());
                            expected = expected.wrapping_add(amount);
                            log.push(expected.to_string());
                        }
                    }
                    _ => {
                        data.total.as_mut().set(value);
                        data.log.as_mut().get_mut().clear();
                        expected = value;
                        log.clear();
                    }
                }
                let borrowed = SyncView::from_mut(&mut raw_cell);
                borrowed.as_mut().set(data.total.as_mut().get());
                prop_assert_eq!(raw_cell.get(), expected);
                prop_assert_eq!(&*data.log.as_mut().get_mut(), &log);
            }
            drop(tx);
            prop_assert!(data.inbox.into_inner().into_iter().eq(pending));
            prop_assert_eq!(data.total.into_inner().into_inner(), expected);
            prop_assert_eq!(data.log.into_inner().into_inner(), log);
        }
    }
}

// The APIs above, composed. Threads parse, redact and dequeue the same shared
// frames at once, and each must see exactly what a sequential model predicts.
mod composed {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::ffi::CStr;
    use std::fmt;
    use std::sync::{Barrier, SyncView};
    use std::thread;

    /// Laid out as `label NUL body ':' token`. The body may contain both delimiters.
    struct Frame {
        raw: Vec<u8>,
        // `Cell` is not `Sync`. Only the wrapper lets threads share a frame.
        claims: SyncView<Cell<usize>>,
    }

    impl Frame {
        fn new(label: &[u8], body: &[u8], token: &str) -> Self {
            Self {
                raw: [label, b"\0", body, b":", token.as_bytes()].concat(),
                claims: SyncView::new(Cell::new(0)),
            }
        }

        fn parts(&self) -> (&CStr, &[u8], &[u8]) {
            let (label, rest) = self.raw.split_once(|&b| b == 0).unwrap();
            let (body, token) = rest.rsplit_once(|&b| b == b':').unwrap();
            let label = CStr::from_bytes_with_nul(&self.raw[..=label.len()]).unwrap();
            (label, body, token)
        }
    }

    impl fmt::Debug for Frame {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let (label, body, token) = self.parts();
            f.debug_struct("Frame")
                .field_with("label", |f| write!(f, "{}", label.display()))
                .field("body", &body)
                .field_with("token", |f| write!(f, "<masked bytes={}>", token.len()))
                .finish()
        }
    }

    fn frame_records() -> impl Strategy<Value = Vec<(Vec<u8>, Vec<u8>, String)>> {
        let label = prop::collection::vec(1..=255u8, 0..24);
        let body = prop::collection::vec(prop_oneof![any::<u8>(), Just(0), Just(b':')], 0..24);
        prop::collection::vec((label, body, "[A-Za-z0-9_-]{8,32}"), 1..=8)
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn threads_parse_redact_and_dequeue_shared_frames_like_the_model(
            records in frame_records(),
            // Indices past the end must leave a queue unchanged.
            plans in prop::collection::vec(prop::collection::vec(0..10usize, 1..=12), 2..=4),
        ) {
            let mut frames: Vec<_> = records.iter().map(|(l, b, t)| Frame::new(l, b, t)).collect();
            let start = Barrier::new(plans.len());
            let logs: Vec<Vec<_>> = thread::scope(|scope| {
                let workers: Vec<_> = plans.iter().map(|plan| {
                    let (frames, start) = (&frames, &start);
                    scope.spawn(move || {
                        let mut queue: Vec<_> = frames.iter().enumerate().collect();
                        start.wait();
                        plan.iter()
                            .map(|&i| queue.try_remove(i).map(|(id, frame)| (id, format!("{frame:?}"))))
                            .collect()
                    })
                }).collect();
                workers.into_iter().map(|worker| worker.join().unwrap()).collect()
            });

            let rendered: Vec<_> = records.iter().map(|(label, body, token)| {
                let label = String::from_utf8_lossy(label);
                format!("Frame {{ label: {label}, body: {body:?}, token: <masked bytes={}> }}", token.len())
            }).collect();
            let mut claimed = vec![0; frames.len()];
            for (plan, log) in plans.iter().zip(&logs) {
                let mut model: VecDeque<_> = rendered.iter().cloned().enumerate().collect();
                for (&index, seen) in plan.iter().zip(log) {
                    let expected = model.remove(index);
                    prop_assert_eq!(seen, &expected);
                    if let Some((id, _)) = expected {
                        claimed[id] += 1;
                    }
                }
            }

            // Sharing is over, so one thread per frame may now mutate its cell.
            thread::scope(|scope| {
                for (id, frame) in frames.iter_mut().enumerate() {
                    let seen = logs.iter().flatten().flatten().filter(move |(claim, _)| *claim == id);
                    scope.spawn(move || frame.claims.as_mut().set(seen.count()));
                }
            });
            let counts: Vec<_> = frames.into_iter().map(|frame| frame.claims.into_inner().into_inner()).collect();
            prop_assert_eq!(counts, claimed);
        }
    }
}

mod wire {
    use super::*;
    use chat_protocol::{HarnessEventPayload as P, *};
    use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};

    const THREAD: &str = "thread-테스트";
    const TIME: &str = "2026-01-01T00:00:00Z";

    fn providers() -> impl Strategy<Value = Provider> {
        prop_oneof![
            Just(Provider::Codex),
            Just(Provider::Claude),
            Just(Provider::Antigravity)
        ]
    }

    fn round_trip(message: WsServerMsg) -> WsServerMsg {
        let bytes = serde_json::to_vec(&message).unwrap();
        let decoded: WsServerMsg = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, message);
        decoded
    }

    fn snapshot(provider: Provider, epoch: &str, seq: u64) -> ThreadSnapshot {
        let thread = HarnessThreadSummary {
            thread_id: THREAD.into(),
            native_resume_id: None,
            provider,
            title: "Offline session".into(),
            cwd: None,
            status: ThreadRunStatus::Idle,
            active_turn_id: None,
            settings: ProviderSettings::default_for(provider),
            pending_approval_count: 0,
            epoch: epoch.into(),
            last_seq: seq,
            last_completed_seq: None, last_completed_turn_id: None,
            updated_at: TIME.into(),
            model: None,
            last_error: None,
            remote_shared: false,
            api_credit_route: None,
            parent_thread_id: None,
            interrupted_reason: None,
            native_synced_at: None,
            native_synced_message_count: None,
            detached_from_native: false,
            cli_sessions: vec![], checkout_root: None,
        };
        ThreadSnapshot {
            thread,
            items: vec![],
            pending_approvals: vec![],
            latest_diff: None,
            latest_plan: vec![],
            token_usage: None,
            rate_limit: None, account_switched: false,
            epoch: epoch.into(),
            seq,
        }
    }

    fn item(id: String, text: String) -> ChatItem {
        ChatItem {
            id,
            turn_id: None,
            role: ChatRole::Assistant,
            kind: ChatItemKind::Message,
            text,
            title: None,
            status: Some("in_progress".into()),
            tool_name: None,
            command: None,
            cwd: None,
            diff: None,
            parent_tool_use_id: None,
            plan_steps: vec![],
            metadata: serde_json::Value::Null,
            timestamp: TIME.into(),
        }
    }

    fn event(base: &ThreadSnapshot, seq: u64, turn: &str, payload: P) -> HarnessEvent {
        let item_id = match &payload {
            P::TextDelta { item_id, .. }
            | P::ReasoningDelta { item_id, .. }
            | P::CommandOutputDelta { item_id, .. } => Some(item_id.clone()),
            P::ItemUpserted { item } => Some(item.id.clone()),
            P::ApprovalOpened { approval } => approval.item_id.clone(),
            _ => None,
        };
        HarnessEvent {
            v: PROTOCOL_VERSION,
            epoch: base.epoch.clone(),
            seq,
            thread_id: base.thread.thread_id.clone(),
            provider: base.thread.provider,
            turn_id: Some(turn.into()),
            item_id,
            timestamp: format!("2026-01-01T00:00:00.{seq:06}Z"),
            payload,
        }
    }

    fn approval(provider: Provider, turn: &str) -> ApprovalRequest {
        ApprovalRequest {
            approval_id: format!("approval-{turn}"),
            thread_id: THREAD.into(),
            turn_id: Some(turn.into()),
            item_id: Some(format!("command-{turn}")),
            provider,
            kind: ApprovalKind::CommandExecution,
            title: "출력 확인".into(),
            description: None,
            command: Some("echo synthetic".into()),
            cwd: None,
            diff: None,
            tool_name: Some("shell".into()),
            tool_input: None,
            questions: vec![],
            options: vec![],
            suppress_always_allow_rule: false,
            revision: 1,
            created_at: TIME.into(),
        }
    }

    fn plan(label: &str) -> Vec<PlanStep> {
        vec![
            PlanStep {
                step: "준비".into(),
                status: "completed".into(),
            },
            PlanStep {
                step: label.into(),
                status: "running".into(),
            },
        ]
    }

    fn turn_payloads(
        provider: Provider,
        turn: &str,
        status: &str,
        units: u16,
        chunks: &[char],
        accept: bool,
    ) -> Vec<P> {
        let answer = format!("reply-{turn}");
        let mut prompt = item(format!("prompt-{turn}"), format!("질문 {units}"));
        prompt.role = ChatRole::User;
        prompt.turn_id = Some(turn.into());
        prompt.status = Some("completed".into());
        let mut payloads = vec![
            P::TurnStarted {
                turn_id: turn.into(),
                model: Some("test-model".into()),
            },
            P::ItemUpserted {
                item: prompt.clone(),
            },
        ];
        prompt.metadata = serde_json::json!({"edited": true});
        prompt.text.push('？');
        payloads.push(P::ItemUpserted { item: prompt });
        payloads.push(P::PlanUpdated {
            explanation: Some("계획 🦀".into()),
            steps: plan(turn),
        });
        let approval = approval(provider, turn);
        payloads.push(P::ApprovalOpened {
            approval: approval.clone(),
        });
        payloads.push(P::ApprovalResolved {
            approval_id: approval.approval_id,
            decision: if accept { "accept" } else { "decline" }.into(),
        });
        for ch in ['한', '🚀'].iter().chain(chunks) {
            payloads.push(P::ReasoningDelta {
                item_id: format!("reason-{turn}"),
                delta: format!("생각{ch}"),
            });
            payloads.push(P::CommandOutputDelta {
                item_id: format!("command-{turn}"),
                delta: format!("출력{ch}\n"),
            });
            payloads.push(P::TextDelta {
                item_id: answer.clone(),
                delta: ch.to_string(),
            });
        }
        payloads.push(P::DiffUpdated {
            diff: format!("-old\n+수정 {units}\n"),
        });
        let input = u64::from(units);
        payloads.push(P::TokenUsageUpdated {
            usage: TurnTokenUsage {
                input_tokens: input,
                cached_input_tokens: input / 2,
                output_tokens: 12,
                reasoning_tokens: 4,
                total_tokens: input + 12,
                model_context_window: Some(128_000),
                total_cost_usd: Some(f64::from(units) / 1024.0),
            },
        });
        payloads.push(P::RateLimitUpdated {
            rate_limit: LiveRateLimit {
                status: "ok".into(),
                window_label: Some("5h".into()),
                utilization: Some(f64::from(units % 17) / 16.0),
                resets_at: Some(TIME.into()),
            },
        });
        let error = match status {
            "completed" => None,
            "failed" => Some("synthetic_failure"),
            "interrupted" => Some("transport_closed"),
            _ => unreachable!(),
        };
        if let Some(code) = error {
            payloads.push(P::Error {
                code: code.into(),
                message: format!("오류 {turn}"),
            });
        }
        payloads.push(P::TurnCompleted {
            turn_id: turn.into(),
            status: status.into(),
            error: error.map(str::to_owned),
        });
        payloads
    }

    fn wire_event(input: HarnessEvent) -> HarnessEvent {
        let WsServerMsg::Event { event } = round_trip(WsServerMsg::Event { event: input }) else {
            unreachable!()
        };
        event
    }

    fn check_permutation(
        base: ThreadSnapshot,
        events: &[HarnessEvent],
        canonical: &OrderedThreadState,
        rng: &mut StdRng,
    ) {
        use ApplyOutcome::*;
        let mut reordered = OrderedThreadState::from_snapshot(base);
        let mut order: Vec<_> = (0..events.len()).collect();
        // Even the worst permutation (seq 1 last) fits the entire gap.
        assert!(events.len() - 1 <= MAX_GAP_BUFFER);
        order.shuffle(rng);
        if order[0] == 0 {
            order.swap(0, 1);
        }
        let mut seen = vec![false; events.len()];
        let mut prefix = 0;
        for (delivered, index) in order.into_iter().enumerate() {
            let next = wire_event(events[index].clone());
            if delivered % 7 == 0 {
                let mut noise = next.clone();
                noise.thread_id = "foreign".into();
                assert_eq!(reordered.apply_event(wire_event(noise)), DuplicateIgnored);
                assert_eq!(reordered.buffered_gap_len(), delivered - prefix);
            }
            let old = prefix;
            seen[index] = true;
            while seen.get(prefix) == Some(&true) {
                prefix += 1;
            }
            let expected = if old == prefix {
                BufferedOutOfOrder
            } else {
                Applied(prefix - old)
            };
            // Redeliver the identical decoded frame. The first duplicate is
            // buffered and the final duplicate has already been applied.
            assert_eq!(reordered.apply_event(next.clone()), expected);
            assert_eq!(reordered.apply_event(next), DuplicateIgnored);
            assert_eq!(reordered.last_seq(), prefix as u64);
            assert_eq!(reordered.buffered_gap_len(), delivered + 1 - prefix);
        }
        assert_eq!(
            reordered.apply_event(wire_event(events[0].clone())),
            DuplicateIgnored
        );
        assert_eq!(reordered.buffered_gap_len(), 0);
        assert_eq!(reordered.snapshot, canonical.snapshot);
    }

    fn delta_event(base: &ThreadSnapshot, offset: u64, text: &str) -> HarnessEvent {
        event(
            base,
            base.seq + offset,
            "turn",
            P::TextDelta {
                item_id: "stream".into(),
                delta: text.into(),
            },
        )
    }

    fn check_recovery(state: &mut OrderedThreadState, fresh: ThreadSnapshot) {
        state.replace_snapshot(fresh.clone());
        assert_eq!(state.snapshot, fresh);
        assert_eq!(state.epoch(), fresh.epoch);
        assert_eq!(state.buffered_gap_len(), 0);
        // Reuse sequence numbers from the discarded gap. None of the old text
        // may be applied when either of the new holes closes.
        assert_eq!(
            state.apply_event(delta_event(&fresh, 1, "하")),
            ApplyOutcome::Applied(1)
        );
        assert_eq!(
            state.apply_event(delta_event(&fresh, 3, "🚀")),
            ApplyOutcome::BufferedOutOfOrder
        );
        assert_eq!(
            state.apply_event(delta_event(&fresh, 2, "나")),
            ApplyOutcome::Applied(2)
        );
        assert_eq!(state.buffered_gap_len(), 0);
        assert_eq!(state.last_seq(), fresh.seq + 3);
        assert_eq!(state.snapshot.items.len(), 1);
        assert_eq!(state.snapshot.items[0].text, "하나🚀");
    }

    #[test]
    fn closing_a_full_gap_applies_the_entire_buffer() {
        let base = snapshot(Provider::Codex, "full", 42);
        let mut state = OrderedThreadState::from_snapshot(base.clone());
        for offset in (2..=MAX_GAP_BUFFER + 1).rev() {
            let future = delta_event(&base, offset as u64, "한");
            assert_eq!(state.apply_event(future), ApplyOutcome::BufferedOutOfOrder);
        }
        assert_eq!(state.buffered_gap_len(), MAX_GAP_BUFFER);
        let first = delta_event(&base, 1, "🚀");
        assert_eq!(
            state.apply_event(first),
            ApplyOutcome::Applied(MAX_GAP_BUFFER + 1)
        );
        assert_eq!(state.last_seq(), base.seq + MAX_GAP_BUFFER as u64 + 1);
        assert_eq!(state.buffered_gap_len(), 0);
        assert_eq!(
            state.snapshot.items[0].text,
            format!("🚀{}", "한".repeat(MAX_GAP_BUFFER))
        );
    }

    // Split the 96 shuffled streams evenly so each provider gets independent
    // permutations, an isolated failure report and its own libtest worker.
    fn check_provider_convergence(provider: Provider, stream_seed: u64) {
        let config = ProptestConfig {
            cases: 32,
            rng_seed: RngSeed::Fixed(stream_seed),
            ..cases()
        };
        proptest!(config, |(
            seed in any::<u64>(),
            turns in prop::collection::vec(
                (any::<u16>(), prop::collection::vec(any::<char>(), 0..=4), any::<bool>()), 3..=5
            )
        )| {
            let mut rng = StdRng::seed_from_u64(seed);
            let mut statuses = ["completed", "failed", "interrupted"];
            statuses.shuffle(&mut rng);
            let base = snapshot(provider, "epoch-a", 0);
            let mut canonical = OrderedThreadState::from_snapshot(base.clone());
            let mut events = Vec::new();
            for (n, (units, chunks, accept)) in turns.iter().enumerate() {
                let turn = format!("turn-{n}");
                let status = statuses[n % statuses.len()];
                for payload in turn_payloads(provider, &turn, status, *units, chunks, *accept) {
                    let event = event(&base, events.len() as u64 + 1, &turn, payload);
                    prop_assert_eq!(canonical.apply_event(event.clone()), ApplyOutcome::Applied(1));
                    let snap = &canonical.snapshot;
                    prop_assert_eq!(snap.thread.last_seq, event.seq);
                    prop_assert_eq!(snap.thread.pending_approval_count, snap.pending_approvals.len());
                    match &event.payload {
                        P::ApprovalOpened { approval } => {
                            prop_assert_eq!(snap.thread.status, ThreadRunStatus::NeedsApproval);
                            prop_assert_eq!(&snap.pending_approvals, std::slice::from_ref(approval));
                        }
                        // `TurnCompleted` also clears approvals, so check while the turn is still running.
                        P::ApprovalResolved { .. } => {
                            prop_assert!(snap.pending_approvals.is_empty());
                            prop_assert_eq!(snap.thread.status, ThreadRunStatus::Running);
                            prop_assert_eq!(snap.thread.active_turn_id.as_ref(), Some(&turn));
                        }
                        _ => {}
                    }
                    events.push(event);
                }
                let snap = &canonical.snapshot;
                prop_assert!(snap.pending_approvals.is_empty());
                prop_assert!(snap.thread.active_turn_id.is_none());
                let reason = (status == "interrupted").then_some("transport_closed");
                prop_assert_eq!(snap.thread.interrupted_reason.as_deref(), reason);
                let expected = if status == "failed" { ThreadRunStatus::Error } else { ThreadRunStatus::Idle };
                prop_assert_eq!(snap.thread.status, expected);
                prop_assert_eq!(&snap.latest_plan[1].status, status);
                let reply_id = format!("reply-{turn}");
                let reply = snap.items.iter().find(|item| item.id == reply_id).unwrap();
                let mut text = "한🚀".to_owned();
                text.extend(chunks);
                prop_assert_eq!(&reply.text, &text);
                prop_assert_eq!(reply.status.as_deref(), Some(status));
            }
            prop_assert_eq!(canonical.buffered_gap_len(), 0);
            check_permutation(base, &events, &canonical, &mut rng);
        });
    }

    #[test]
    fn shuffled_codex_turns_with_duplicates_and_foreign_events_converge() {
        check_provider_convergence(Provider::Codex, 0x1010_0001);
    }

    #[test]
    fn shuffled_claude_turns_with_duplicates_and_foreign_events_converge() {
        check_provider_convergence(Provider::Claude, 0x1010_0002);
    }

    #[test]
    fn shuffled_antigravity_turns_with_duplicates_and_foreign_events_converge() {
        check_provider_convergence(Provider::Antigravity, 0x1010_0003);
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn epoch_mismatch_discards_buffer_even_for_old_sequences(
            provider in providers(),
            start in 1..1_000_000u64,
            gap in 1..=MAX_GAP_BUFFER,
            seq in prop_oneof![Just(0u64), any::<u64>()],
            new_epoch in any::<u64>(),
        ) {
            let base = snapshot(provider, "original", start);
            let mut state = OrderedThreadState::from_snapshot(base.clone());
            for offset in 2..=gap as u64 + 1 {
                prop_assert_eq!(state.apply_event(delta_event(&base, offset, "old")), ApplyOutcome::BufferedOutOfOrder);
            }
            prop_assert_eq!(state.buffered_gap_len(), gap);
            let fresh = snapshot(provider, &format!("restarted-{new_epoch}"), start);
            let mut mismatch = delta_event(&fresh, 1, "discarded");
            mismatch.seq = seq;
            prop_assert_eq!(state.apply_event(mismatch), ApplyOutcome::NeedsResync);
            prop_assert_eq!(state.buffered_gap_len(), 0);
            prop_assert_eq!(&state.snapshot, &base);
            check_recovery(&mut state, fresh);
        }

        #[test]
        fn only_a_distinct_gap_past_capacity_forces_resync(
            provider in providers(),
            start in 0..1_000_000u64,
            duplicate in 0..MAX_GAP_BUFFER,
            stride in 1..=1024u64,
        ) {
            let base = snapshot(provider, "original", start);
            let mut state = OrderedThreadState::from_snapshot(base.clone());
            let future = |i: usize| delta_event(&base, 2 + i as u64 * stride, "old");
            for i in 0..MAX_GAP_BUFFER {
                prop_assert_eq!(state.apply_event(future(i)), ApplyOutcome::BufferedOutOfOrder);
                prop_assert_eq!(state.buffered_gap_len(), i + 1);
            }
            prop_assert_eq!(state.apply_event(future(duplicate)), ApplyOutcome::DuplicateIgnored);
            prop_assert_eq!(state.buffered_gap_len(), MAX_GAP_BUFFER);
            prop_assert_eq!(state.apply_event(future(MAX_GAP_BUFFER)), ApplyOutcome::NeedsResync);
            prop_assert_eq!(state.buffered_gap_len(), 0);
            prop_assert_eq!(&state.snapshot, &base);
            check_recovery(&mut state, base);
        }
    }

    fn transcript(provider: Provider, count: usize) -> RemoteSessionTranscript {
        RemoteSessionTranscript {
            id: "session-1".into(),
            provider,
            title: "오프라인".into(),
            cwd: None,
            project: None,
            cli_resumable: true,
            status: "running".into(),
            turn_completed: false,
            active_run: true,
            live_activity: Some("typing".into()),
            updated_at: Some(TIME.into()),
            revision: 1,
            latest_plan: vec![],
            items: (0..count)
                .map(|i| item(format!("start-{i}"), format!("준비 {i}")))
                .collect(),
        }
    }

    fn reject_unchanged(base: &RemoteSessionTranscript, invalid: RemoteSessionDelta) {
        assert!(!base.accepts_delta(&invalid));
        assert_eq!(base.apply_delta(&invalid), None);
        let mut receiver = base.clone();
        assert_eq!(receiver.apply_delta_in_place(invalid), None);
        assert_eq!(&receiver, base);
    }

    // The generator knows exactly how many unique items were retained. Check
    // that shape too, so returning None or always sending all items cannot pass.
    fn check_transition(
        base: &RemoteSessionTranscript,
        next: RemoteSessionTranscript,
        expected: Option<(usize, usize)>,
    ) -> RemoteSessionTranscript {
        let diff = base.diff_to(&next);
        assert_eq!(diff.as_ref().map(|d| (d.drop_prefix, d.keep_len)), expected);
        let Some(delta) = diff else {
            let msg = round_trip(WsServerMsg::SessionSnapshot { transcript: next });
            let WsServerMsg::SessionSnapshot { transcript } = msg else {
                unreachable!()
            };
            return transcript;
        };
        let WsServerMsg::SessionDelta { delta } = round_trip(WsServerMsg::SessionDelta { delta })
        else {
            unreachable!()
        };
        assert_eq!(delta.base_revision, base.revision);
        assert_eq!(delta.base_item_count, base.items.len());
        assert_eq!(delta.items, next.items[delta.keep_len..]);
        assert!(base.accepts_delta(&delta));
        assert_eq!(base.apply_delta(&delta), Some(next.clone()));

        let mut stale = delta.clone();
        stale.base_revision = stale.base_revision.wrapping_add(1);
        reject_unchanged(base, stale);
        let mut stale = delta.clone();
        stale.base_item_count += 1;
        reject_unchanged(base, stale);
        let mut invalid_range = delta.clone();
        invalid_range.drop_prefix = usize::MAX;
        reject_unchanged(base, invalid_range);

        let mut receiver = base.clone();
        assert_eq!(receiver.apply_delta_in_place(delta), Some(base != &next));
        assert_eq!(receiver, next);
        receiver
    }

    #[derive(Clone, Copy, Debug)]
    enum Change {
        Roll,
        Append,
        Stream,
        Metadata,
        Same,
        Replace,
    }

    const CHANGES: [Change; 6] = [
        Change::Roll,
        Change::Append,
        Change::Stream,
        Change::Metadata,
        Change::Same,
        Change::Replace,
    ];

    fn transition(
        base: &RemoteSessionTranscript,
        step: usize,
        change: Change,
        amount: usize,
    ) -> RemoteSessionTranscript {
        let mut next = base.clone();
        let len = base.items.len();
        let fresh = |i| item(format!("new-{step}-{i}"), format!("응답 🚀 {amount}/{i}"));
        // Freeze the revision on metadata-only changes so a receiver cannot
        // rely on the revision alone to decide whether its state changed.
        if !matches!(change, Change::Same | Change::Metadata) {
            next.revision += 1;
            next.updated_at = Some(format!("2026-01-01T00:00:{step:02}Z"));
        }
        let expected = match change {
            Change::Roll => {
                let drop = 1 + amount % (len - 1);
                next.items.drain(..drop);
                next.items.extend((0..drop).map(fresh));
                Some((drop, len - drop))
            }
            Change::Append => {
                next.items.extend((0..1 + amount % 3).map(fresh));
                Some((0, len))
            }
            Change::Stream => {
                next.items
                    .last_mut()
                    .unwrap()
                    .text
                    .push_str(&format!(" 한글🦀{amount}"));
                Some((0, len - 1))
            }
            Change::Metadata => {
                next.active_run = !base.active_run;
                next.turn_completed = !next.active_run;
                next.status = if next.active_run {
                    "running"
                } else {
                    "completed"
                }
                .into();
                next.live_activity = next.active_run.then(|| "typing".into());
                next.title = format!("상태 {step}");
                next.project = Some(format!("project-{amount}"));
                next.cli_resumable = !base.cli_resumable;
                next.cwd = Some("/synthetic".into());
                next.latest_plan = plan(&next.status);
                Some((0, len))
            }
            Change::Same => Some((0, len)),
            Change::Replace => {
                next.items = (0..2 + amount % 4).map(fresh).collect();
                None
            }
        };
        check_transition(base, next, expected)
    }

    #[test]
    fn empty_disjoint_and_foreign_transcripts_require_snapshots() {
        let empty = transcript(Provider::Codex, 0);
        let one = transcript(Provider::Codex, 1);
        check_transition(&empty, empty.clone(), None);
        check_transition(&empty, one.clone(), None);
        check_transition(&one, empty, None);
        let mut streamed = one.clone();
        streamed.items[0].text.push('한');
        check_transition(&one, streamed, None);
        let mut other = one.clone();
        other.id.push_str("-other");
        check_transition(&one, other, None);
        check_transition(&one, transcript(Provider::Claude, 1), None);
    }

    proptest! {
        #![proptest_config(cases())]
        #[test]
        fn rolling_transcript_streams_match_both_delta_apis(
            provider in providers(),
            initial_len in 2..=8usize,
            seed in any::<u64>(),
            amounts in prop::collection::vec(any::<usize>(), 6..=14),
            extra in prop::collection::vec(prop::sample::select(CHANGES.to_vec()), 8),
        ) {
            let mut required = CHANGES;
            required.shuffle(&mut StdRng::seed_from_u64(seed));
            let mut base = transcript(provider, initial_len);
            let changes = required.into_iter().chain(extra);
            for (step, (change, amount)) in changes.zip(amounts).enumerate() {
                base = transition(&base, step, change, amount);
            }
        }
    }
}
