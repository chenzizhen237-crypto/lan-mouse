use super::*;
use FrontendRequest as Req;
use Position::*;
use lan_mouse_ipc::Status as Switch;

const COMMIT: [u8; 8] = *b"abcd1234";
const LAPTOP: Rect = Rect::new(0, 0, 1500, 1000);

fn fingerprint(pair: &str) -> String {
    [pair; 32].join(":")
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

fn addr(ip: &str) -> SocketAddr {
    SocketAddr::new(self::ip(ip), 4242)
}

fn client(host: &str, address: &str, pos: Position) -> (ClientConfig, ClientState) {
    let config = ClientConfig {
        hostname: Some(host.into()),
        pos,
        ..Default::default()
    };
    let state = ClientState {
        active: true,
        ips: [ip(address)].into(),
        ..Default::default()
    };
    (config, state)
}

fn connect((config, state): (ClientConfig, ClientState)) -> (ClientConfig, ClientState) {
    let state = ClientState {
        active_addr: state.ips.iter().next().map(|&ip| SocketAddr::new(ip, 4242)),
        alive: true,
        peer_commit: Some(COMMIT),
        ..state
    };
    (config, state)
}

struct Test {
    model: Model,
    now: Instant,
}

impl Test {
    /// connected to the service, with studio at the right and desktop at the left
    fn new() -> Self {
        let mut test = Self::empty();
        let studio = client("studio.local", "10.0.0.1", Right);
        let desktop = client("desktop", "10.0.0.2", Left);
        test.apply(FrontendEvent::Enumerate(vec![
            (0, studio.0, studio.1),
            (1, desktop.0, desktop.1),
        ]));
        test
    }

    fn empty() -> Self {
        let now = Instant::now();
        let mut model = Model::new("mac".into(), "0.12.0".into(), COMMIT, now);
        model.service_connected();
        model.apply(FrontendEvent::Enumerate(vec![]), now);
        Self { model, now }
    }

    fn apply(&mut self, event: FrontendEvent) -> Vec<Effect> {
        self.model.apply(event, self.now)
    }

    fn state(&mut self, handle: ClientHandle, client: (ClientConfig, ClientState)) {
        self.apply(FrontendEvent::State(handle, client.0, client.1));
    }

    /// studio at the right and desktop at the left of a laptop, all of known size
    fn arranged() -> Self {
        let mut test = Self::new();
        test.apply(FrontendEvent::Displays(vec![LAPTOP]));
        for (handle, x, y) in [(0, 1500, 0), (1, -1500, 0)] {
            let device = &test.model.devices[&handle];
            let (mut config, mut state) = (device.config.clone(), device.state.clone());
            config.place = Some(Point { x, y });
            state.displays = vec![LAPTOP];
            test.state(handle, (config, state));
        }
        test
    }

    /// `None` if nothing happens
    fn put(&mut self, handle: ClientHandle, x: i32, y: i32) -> Option<Point> {
        let landing = self.model.landing(handle, Point { x, y }, 50).unwrap();
        match requests(self.model.put_device(handle, landing))[..] {
            [] => None,
            [Req::UpdatePlace(h, place)] if h == handle => Some(place),
            ref requests => panic!("{requests:?}"),
        }
    }

    fn attempt(&mut self, fingerprint: &str) -> Vec<Effect> {
        let fingerprint = fingerprint.to_owned();
        self.apply(FrontendEvent::ConnectionAttempt { fingerprint })
    }

    fn problem_after(&self, seconds: u64) -> Option<Problem> {
        self.model.problem(self.now + Duration::from_secs(seconds))
    }
}

fn requests(effects: Vec<Effect>) -> Vec<Req> {
    let request = |effect| match effect {
        Effect::Request(request) => Some(request),
        _ => None,
    };
    effects.into_iter().filter_map(request).collect()
}

#[test]
fn enumerate_replaces_the_list() {
    let mut test = Test::new();
    test.model.select(1);
    test.model.advanced = true;
    let (config, state) = client("studio", "10.0.0.1", Top);
    test.apply(FrontendEvent::Enumerate(vec![(0, config, state)]));
    assert_eq!(test.model.devices.len(), 1);
    assert_eq!(test.model.devices[&0].config.pos, Top);
    assert_eq!(test.model.selected(), Some(0));
    assert!(!test.model.advanced);
}

#[test]
fn deleted_devices_disappear_with_their_dialog() {
    let mut test = Test::new();
    test.apply(FrontendEvent::ActiveClient(Some(0)));
    test.model.dialog = Some(Dialog::RemoveDevice(0));
    test.apply(FrontendEvent::Deleted(0));
    assert_eq!(test.model.dialog, None);
    assert_eq!(test.model.control, Control::Unknown);
    test.apply(FrontendEvent::NoSuchClient(1));
    assert_eq!(test.model.screen(), Screen::NoDevices);
}

#[test]
fn status_only_claims_what_is_known() {
    let mut test = Test::new();
    assert_eq!(test.model.status(0), Status::NotConnected);
    assert!(!Status::NotConnected.is_error());

    let studio = connect(client("studio", "10.0.0.1", Right));
    test.state(0, studio.clone());
    assert_eq!(test.model.status(0), Status::Connected);
    assert_eq!(test.model.peer_version(0), Some(PeerVersion::Same));

    test.apply(FrontendEvent::ActiveClient(Some(0)));
    assert_eq!(test.model.status(0), Status::Here);
    assert!(!test.model.local_has_input());
    test.apply(FrontendEvent::ActiveClient(None));
    assert!(test.model.local_has_input());

    let mut off = studio.clone();
    off.1.active = false;
    test.state(0, off);
    assert_eq!(test.model.status(0), Status::Off);

    let mut lost = client("studio", "10.0.0.1", Right);
    lost.1.ips.clear();
    test.state(0, lost.clone());
    assert_eq!(test.model.status(0), Status::NoAddress);
    lost.1.resolving = true;
    test.state(0, lost);
    assert_eq!(test.model.status(0), Status::Resolving);
}

#[test]
fn missing_emulation_is_reported_once_the_peer_had_time_to_answer() {
    let mut test = Test::new();
    let mut studio = connect(client("studio", "10.0.0.1", Right));
    studio.1.alive = false;
    test.state(0, studio.clone());
    assert_eq!(test.model.status(0), Status::Connected);
    assert_eq!(test.model.checks(0)[3].result, CheckResult::Unchecked);
    test.state(0, studio);
    assert_eq!(test.model.status(0), Status::Blocked);
    assert_eq!(test.model.checks(0)[3].result, CheckResult::Bad);
}

#[test]
fn checks_do_not_guess() {
    use CheckResult::*;
    let results = |test: &Test| test.model.checks(0).map(|check| check.result);
    let mut test = Test::new();
    assert_eq!(results(&test), [Good, Unchecked, Unchecked, Unchecked]);
    test.model.devices.get_mut(&0).unwrap().failure = Some(Failure::NotTrustedByPeer);
    assert_eq!(results(&test), [Good, Good, Bad, Unchecked]);
    test.model.devices.get_mut(&0).unwrap().failure = Some(Failure::NoAnswer);
    assert_eq!(results(&test), [Good, Bad, Unchecked, Unchecked]);
    // a connection disproves the failure
    test.state(0, connect(client("studio", "10.0.0.1", Right)));
    assert_eq!(results(&test), [Good; 4]);
}

#[test]
fn dropped_devices_touch_and_never_overlap() {
    let mut test = Test::arranged();
    // with any offset, unless it is almost aligned
    assert_eq!(test.put(0, 1700, 300), Some(Point { x: 1500, y: 300 }));
    assert_eq!(test.put(0, 1700, 30), Some(Point { x: 1500, y: 0 }));
    // it is there already
    assert_eq!(test.put(0, 1510, 10), None);
    for (x, y) in [
        (-1500, 0),
        (-1500, 700),
        (0, 0),
        (200, -3000),
        (9000, 9000),
        (-1400, -900),
    ] {
        test.put(0, x, y);
        let places = test.model.arrangement();
        assert!(!places[&0].overlaps(&places[&1]), "{places:?}");
        assert!(!places[&0].overlaps(&LAPTOP), "{places:?}");
        // the side is what other frontends show
        let side = test.model.side(&places[&0]);
        assert_eq!(test.model.devices[&0].config.pos, side);
    }
}

#[test]
fn devices_share_a_side() {
    let mut test = Test::arranged();
    assert_eq!(test.put(0, 1500, -600), Some(Point { x: 1500, y: -600 }));
    // aligned with the lower edge of studio
    assert_eq!(test.put(1, 1600, 420), Some(Point { x: 1500, y: 400 }));
    let devices = &test.model.devices;
    assert_eq!([0, 1].map(|h| devices[&h].config.pos), [Right, Right]);
}

#[test]
fn arrow_keys_move_a_device_without_waiting_for_the_service() {
    let mut test = Test::arranged();
    for y in [40, 80] {
        let expected = Req::UpdatePlace(0, Point { x: 1500, y });
        assert_eq!(requests(test.model.nudge_device(0, Bottom)), [expected]);
    }
    // around the corner
    for _ in 0..40 {
        test.model.nudge_device(0, Bottom);
    }
    let place = test.model.arrangement()[&0];
    assert_eq!(place.y, 1000);
    assert_eq!(test.model.devices[&0].config.pos, Bottom);
    assert_eq!(test.model.nudge_device(9, Bottom), []);
}

#[test]
fn late_answers_do_not_move_a_device_back() {
    let mut test = Test::arranged();
    let answer = |test: &mut Test, y| {
        let device = &test.model.devices[&0];
        let (mut config, state) = (device.config.clone(), device.state.clone());
        (config.place, config.pos) = (Some(Point { x: 1500, y }), Right);
        test.state(0, (config, state));
        test.model.arrangement()[&0].y
    };
    test.model.nudge_device(0, Bottom);
    test.model.nudge_device(0, Bottom);
    // something else has changed before, then the answer to the first one
    for y in [0, 40] {
        assert_eq!(answer(&mut test, y), 80);
    }
    let expected = Req::UpdatePlace(0, Point { x: 1500, y: 120 });
    assert_eq!(requests(test.model.nudge_device(0, Bottom)), [expected]);
    assert_eq!(answer(&mut test, 80), 120);
    assert_eq!(answer(&mut test, 120), 120);
    // from now on, others can move it as well, and the service may know better
    assert_eq!(answer(&mut test, 300), 300);
    test.model.nudge_device(0, Bottom);
    assert_eq!(answer(&mut test, 500), 500);
    // there is no answer
    test.model.nudge_device(0, Bottom);
    let y = |test: &Test| test.model.arrangement()[&0].y;
    test.model.tick(test.now);
    assert_eq!(y(&test), 540);
    test.model.tick(test.now + ANSWER_TIME);
    assert_eq!(y(&test), 500);
}

#[test]
fn device_which_is_off_is_not_in_the_way() {
    let mut test = Test::arranged();
    let before = test.model.arrangement()[&1];
    let (mut config, mut state) = client("off", "10.0.0.7", Left);
    config.place = Some(Point { x: -1500, y: 10 });
    state.active = false;
    // this comes before the other one
    let device = test.model.devices.remove(&0).unwrap();
    test.model.devices.insert(2, device);
    test.apply(FrontendEvent::Created(0, config, state));
    let places = test.model.arrangement();
    assert_eq!(places[&1], before);
    assert!(!places[&0].overlaps(&before));
}

#[test]
fn nothing_is_moved_without_the_service() {
    let mut test = Test::arranged();
    test.model.service_lost(test.now);
    assert_eq!(test.put(0, 1500, 300), None);
    assert_eq!(test.model.nudge_device(0, Top), []);
    assert_eq!(test.model.arrangement()[&0].y, 0);
}

#[test]
fn devices_stay_visible_when_displays_change() {
    let mut test = Test::arranged();
    let second = Rect::new(1500, 0, 1920, 1080);
    // studio is where the new display is now
    test.apply(FrontendEvent::Displays(vec![LAPTOP, second]));
    let place = test.model.arrangement()[&0];
    assert!(!place.overlaps(&second) && !place.overlaps(&LAPTOP));
    // and returns together with the old arrangement
    test.apply(FrontendEvent::Displays(vec![LAPTOP]));
    assert_eq!(
        test.model.arrangement()[&0].origin(),
        Point { x: 1500, y: 0 }
    );
}

#[test]
fn any_number_of_devices_is_on_if_the_displays_are_known() {
    let mut test = Test::arranged();
    for (handle, pos) in [(2, Right), (3, Top), (4, Bottom)] {
        let (config, state) = client("x", "10.0.0.7", pos);
        test.apply(FrontendEvent::Created(handle, config, state));
    }
    assert_eq!(
        test.model.set_active(2, true),
        [Effect::Request(Req::Activate(2, true))]
    );
    test.model.add_device("new", "4242").unwrap();
    let created = FrontendEvent::Created(5, Default::default(), Default::default());
    let requests = requests(test.apply(created));
    let [.., Req::UpdatePlace(5, place), Req::Activate(5, true)] = requests[..] else {
        panic!("{requests:?}");
    };
    let new = Rect::new(place.x, place.y, ASSUMED_SIZE.0, ASSUMED_SIZE.1);
    let mut others = test.model.arrangement();
    others.remove(&5);
    assert!(others.values().all(|other| !other.overlaps(&new)));
}

#[test]
fn new_devices_prefer_a_free_side() {
    let mut test = Test::arranged();
    test.model.add_device("new", "4242").unwrap();
    let created = FrontendEvent::Created(2, Default::default(), Default::default());
    let requests = requests(test.apply(created));
    // centred above the laptop
    let place = Point { x: -210, y: -1080 };
    assert!(
        requests.contains(&Req::UpdatePlace(2, place)),
        "{requests:?}"
    );
}

#[test]
fn only_sides_are_used_if_the_displays_are_not_known() {
    let mut test = Test::new();
    let left = test.model.arrangement()[&1];
    let landing = test.model.landing(0, left.origin(), 50).unwrap();
    assert_eq!(test.model.side(&landing), Left);
    assert_eq!(
        requests(test.model.put_device(0, landing)),
        [
            Req::UpdatePosition(1, Right),
            Req::UpdatePosition(0, Left),
            Req::Activate(0, true)
        ]
    );
    assert_eq!(
        requests(test.model.nudge_device(0, Top)),
        [Req::UpdatePosition(0, Top)]
    );
}

#[test]
fn moving_to_a_free_side() {
    let mut test = Test::new();
    assert_eq!(
        requests(test.model.move_device(0, Top)),
        [Req::UpdatePosition(0, Top)]
    );
    assert_eq!(test.model.move_device(0, Right), []);
    assert_eq!(test.model.move_device(9, Top), []);
}

#[test]
fn moving_to_a_taken_side_swaps() {
    let mut test = Test::new();
    assert_eq!(
        requests(test.model.move_device(0, Left)),
        [
            Req::UpdatePosition(1, Right),
            Req::UpdatePosition(0, Left),
            Req::Activate(0, true)
        ]
    );
    // a device that is off does not take the place of another one
    let mut studio = client("studio", "10.0.0.1", Right);
    studio.1.active = false;
    test.state(0, studio);
    assert_eq!(
        requests(test.model.move_device(0, Left)),
        [Req::UpdatePosition(0, Left)]
    );
    assert_eq!(
        requests(test.model.move_device(1, Right)),
        [Req::UpdatePosition(1, Right)]
    );
}

#[test]
fn switching_on_tells_which_device_is_switched_off() {
    let mut test = Test::new();
    let mut studio = client("studio", "10.0.0.1", Left);
    studio.1.active = false;
    test.state(0, studio);
    assert_eq!(
        test.model.set_active(0, true),
        [
            Effect::Request(Req::Activate(0, true)),
            Effect::Toast(Toast::SwitchedOff("desktop".into()))
        ]
    );
    assert_eq!(
        test.model.set_active(1, false),
        [Effect::Request(Req::Activate(1, false))]
    );
}

#[test]
fn adding_a_device() {
    let mut test = Test::new();
    test.model.dialog = Some(Dialog::AddDevice);
    assert_eq!(
        test.model.add_device("", "4242"),
        Err(InputError::AddressMissing)
    );
    assert_eq!(test.model.dialog, Some(Dialog::AddDevice), "stays open");
    assert_eq!(
        test.model.add_device("10.0.0.9", "5000"),
        Ok(vec![Effect::Request(Req::Create)])
    );
    assert_eq!(test.model.dialog, None);

    // a device that is not empty was created by someone else
    let (config, state) = client("other", "10.0.0.8", Bottom);
    assert_eq!(test.apply(FrontendEvent::Created(7, config, state)), []);

    let created = FrontendEvent::Created(2, Default::default(), Default::default());
    assert_eq!(
        requests(test.apply(created.clone())),
        [
            Req::UpdateFixIps(2, vec![ip("10.0.0.9")]),
            Req::UpdatePort(2, 5000),
            Req::UpdatePosition(2, Top),
            Req::Activate(2, true)
        ]
    );
    assert_eq!(test.model.selected(), Some(2));
    assert_eq!(test.apply(created), [], "only once");
}

#[test]
fn a_device_without_a_free_side_is_added_switched_off() {
    let mut test = Test::new();
    for (handle, pos) in [(2, Top), (3, Bottom)] {
        let (config, state) = client("x", "10.0.0.7", pos);
        test.apply(FrontendEvent::Created(handle, config, state));
    }
    test.model.add_device("new", "4242").unwrap();
    let created = FrontendEvent::Created(4, Default::default(), Default::default());
    let effects = test.apply(created);
    assert!(!effects.contains(&Effect::Request(Req::Activate(4, true))));
    assert_eq!(
        effects.last(),
        Some(&Effect::Toast(Toast::AddedSwitchedOff))
    );
}

#[test]
fn changing_the_address() {
    let mut test = Test::new();
    let mut set = |input| test.model.set_address(0, input).map(requests);
    assert_eq!(set("studio.local"), Ok(vec![]));
    assert_eq!(
        set("tim"),
        Ok(vec![Req::UpdateHostname(0, Some("tim".into()))])
    );
    assert_eq!(
        set("10.0.0.5"),
        Ok(vec![
            Req::UpdateHostname(0, None),
            Req::UpdateFixIps(0, vec![ip("10.0.0.5")])
        ])
    );
    assert_eq!(set("a b"), Err(InputError::AddressInvalid));

    // addresses that were shown are replaced by a host name
    let mut studio = client("studio", "10.0.0.1", Right);
    studio.0.hostname = None;
    studio.0.fix_ips = vec![ip("10.0.0.1")];
    test.state(0, studio);
    assert_eq!(
        test.model.set_address(0, "studio").map(requests),
        Ok(vec![
            Req::UpdateFixIps(0, vec![]),
            Req::UpdateHostname(0, Some("studio".into()))
        ])
    );
}

#[test]
fn commands_are_saved() {
    let mut test = Test::new();
    assert_eq!(test.model.set_enter_command(0, "  "), []);
    assert_eq!(
        requests(test.model.set_enter_command(0, "true")),
        [
            Req::UpdateEnterHook(0, Some("true".into())),
            Req::SaveConfiguration
        ]
    );
    assert_eq!(
        requests(test.model.set_leave_command(1, "true")),
        [
            Req::UpdateLeaveHook(1, Some("true".into())),
            Req::SaveConfiguration
        ]
    );
}

#[test]
fn rejected_peers_are_asked_about_one_after_another() {
    let (a, b) = (fingerprint("aa"), fingerprint("bb"));
    let mut test = Test::new();
    assert_eq!(test.attempt(&a), [Effect::ShowWindow]);
    assert_eq!(test.attempt(&a), [], "already shown");
    assert_eq!(test.attempt(&b), [], "waits for the first");
    let shown = |test: &Test| match &test.model.dialog {
        Some(Dialog::TrustPeer { fingerprint, .. }) => Some(fingerprint.clone()),
        _ => None,
    };
    assert_eq!(shown(&test), Some(a.clone()));
    test.model.close_dialog(Some(test.now));
    assert_eq!(shown(&test), Some(b.clone()));

    let effects = test.model.trust(&b, " studio ").unwrap();
    assert_eq!(requests(effects), [Req::AuthorizeKey("studio".into(), b)]);
    assert_eq!(test.model.dialog, None);

    // the user said no a moment ago
    assert_eq!(test.attempt(&a), []);
    test.now += DISMISS_TIME;
    assert_eq!(test.attempt(&a), [Effect::ShowWindow]);
}

#[test]
fn a_rejected_peer_does_not_replace_another_dialog() {
    let mut test = Test::new();
    test.model.dialog = Some(Dialog::Port);
    assert_eq!(test.attempt(&fingerprint("aa")), []);
    assert_eq!(test.model.dialog, Some(Dialog::Port));
    test.model.close_dialog(Some(test.now));
    assert!(matches!(test.model.dialog, Some(Dialog::TrustPeer { .. })));
}

#[test]
fn a_rejected_peer_is_only_matched_by_a_known_certificate() {
    let a = fingerprint("aa");
    let mut test = Test::new();
    test.attempt(&a);
    assert_eq!(test.model.status(0), Status::NotConnected);
    assert_eq!(test.model.last_rejected, Some(a.clone()));
    let Some(Dialog::TrustPeer { name, .. }) = &test.model.dialog else {
        panic!("not asked");
    };
    assert_eq!(name, "");

    let mut test = Test::new();
    test.apply(FrontendEvent::DeviceConnected {
        addr: addr("10.0.0.1"),
        fingerprint: a.clone(),
    });
    test.attempt(&a);
    assert_eq!(test.model.status(0), Status::PeerNotTrusted);
    assert_eq!(test.model.status(1), Status::NotConnected);
    let Some(Dialog::TrustPeer { name, .. }) = &test.model.dialog else {
        panic!("not asked");
    };
    assert_eq!(name, "studio");

    // trusted elsewhere, e.g. in the config file
    test.apply(FrontendEvent::AuthorizedUpdated([(a, "j".into())].into()));
    assert_eq!(test.model.dialog, None);
    assert_eq!(test.model.last_rejected, None);
    assert_eq!(test.model.status(0), Status::NotConnected);
}

#[test]
fn malformed_fingerprints_are_never_sent() {
    let mut test = Test::new();
    test.model.dialog = Some(Dialog::AddFingerprint);
    let own = fingerprint("cc");
    test.apply(FrontendEvent::PublicKeyFingerprint(own.clone()));
    for (input, error) in [
        ("", InputError::FingerprintMissing),
        ("ab:cd", InputError::FingerprintInvalid),
        (own.as_str(), InputError::FingerprintOwn),
    ] {
        assert_eq!(test.model.trust(input, "x"), Err(error));
    }
    let good = fingerprint("aa");
    assert_eq!(test.model.trust(&good, " "), Err(InputError::NameMissing));
    assert_eq!(test.model.dialog, Some(Dialog::AddFingerprint));
}

#[test]
fn port_changes() {
    let mut test = Test::new();
    assert_eq!(test.apply(FrontendEvent::PortChanged(4242, None)), []);
    assert_eq!(test.model.change_port("4242"), Ok(vec![]));
    assert_eq!(
        test.model.change_port("5000").map(requests),
        Ok(vec![Req::ChangePort(5000)])
    );
    assert_eq!(test.model.change_port("0"), Err(InputError::PortInvalid));
    assert_eq!(
        test.apply(FrontendEvent::PortChanged(5000, None)),
        [Effect::Toast(Toast::PortChanged(5000))]
    );
    assert_eq!(
        test.apply(FrontendEvent::PortChanged(5000, Some("in use".into()))),
        [Effect::Toast(Toast::PortFailed("in use".into()))]
    );
    assert_eq!(test.model.port, Some(5000));
}

#[test]
fn release_bind_is_the_configured_one() {
    let mut test = Test::new();
    assert_eq!(test.model.release_bind, None);
    test.apply(FrontendEvent::ReleaseBind(vec![30, 31]));
    test.model.record_release_bind();
    let Some(Dialog::ReleaseBind(recorder)) = &mut test.model.dialog else {
        panic!("not recording");
    };
    assert_eq!(recorder.combination(), [30, 31]);
    recorder.press(29);
    recorder.release(29);
    assert_eq!(test.model.save_release_bind(), [], "one key is not enough");
    let Some(Dialog::ReleaseBind(recorder)) = &mut test.model.dialog else {
        panic!("closed");
    };
    recorder.press(29);
    recorder.press(56);
    recorder.release_all();
    assert_eq!(
        requests(test.model.save_release_bind()),
        [Req::SetReleaseBind(vec![29, 56])]
    );
    assert_eq!(
        test.model.release_bind,
        Some(vec![30, 31]),
        "until confirmed"
    );
}

#[test]
fn a_lost_service_is_not_shown_as_connected() {
    let mut test = Test::new();
    test.state(0, connect(client("studio", "10.0.0.1", Right)));
    test.apply(FrontendEvent::ActiveClient(Some(0)));
    test.apply(FrontendEvent::CaptureStatus(Switch::Disabled));
    test.model.service_lost(test.now);
    assert_eq!(test.model.status(0), Status::Stopped);
    assert_eq!(test.model.control, Control::Unknown);
    assert!(!test.model.local_has_input());
    assert_eq!(test.model.screen(), Screen::Desk);
    assert_eq!(test.problem_after(0), None);
    assert_eq!(test.problem_after(5), Some(Problem::ServiceMissing));

    test.model.tick(test.now + Duration::from_secs(14));
    assert_eq!(test.problem_after(14), Some(Problem::ServiceMissing));
    test.model.tick(test.now + Duration::from_secs(15));
    let gone = Some(Problem::ServiceStopped(Stop::Gone));
    assert_eq!(test.problem_after(15), gone);
    assert!(test.model.local_has_input());
    // it is still looked for
    test.model.service_restarting(test.now);
    assert_eq!(test.problem_after(0), None);
}

#[test]
fn a_new_service_numbers_the_devices_anew() {
    let mut test = Test::new();
    test.model.select(1);
    test.model.dialog = Some(Dialog::RemoveDevice(1));
    test.model.service_stopped(Stop::Frozen, test.now);
    test.model.service_lost(test.now);
    let frozen = Some(Problem::ServiceStopped(Stop::Frozen));
    assert_eq!(test.problem_after(0), frozen);
    assert!(requests(test.model.service_connected()).contains(&Req::WatchControl));
    assert_eq!(test.problem_after(9), None);
    assert!(test.model.devices.is_empty());
    assert_eq!(test.model.dialog, None, "it would remove another device");
    assert_eq!(test.model.screen(), Screen::Starting);
    let (config, state) = client("desktop", "10.0.0.2", Left);
    test.apply(FrontendEvent::Enumerate(vec![(0, config, state)]));
    assert_eq!(test.model.selected(), Some(0));
    assert_eq!(test.model.status(0), Status::NotConnected);
}

#[test]
fn capture_and_emulation_get_time_to_start() {
    let mut test = Test::new();
    test.apply(FrontendEvent::CaptureStatus(Switch::Disabled));
    test.apply(FrontendEvent::EmulationStatus(Switch::Disabled));
    assert_eq!(test.problem_after(1), None);
    assert_eq!(test.problem_after(3), Some(Problem::BothOff));
    test.apply(FrontendEvent::CaptureStatus(Switch::Enabled));
    assert_eq!(test.problem_after(3), Some(Problem::EmulationOff));
    test.apply(FrontendEvent::EmulationStatus(Switch::Enabled));
    assert_eq!(test.problem_after(9), None);
}

#[test]
fn screens() {
    let now = Instant::now();
    let mut model = Model::new("mac".into(), "0.12.0".into(), COMMIT, now);
    assert_eq!(model.screen(), Screen::Starting);
    let permissions = |accessibility, input_monitoring| {
        Some(Permissions {
            accessibility,
            input_monitoring,
        })
    };
    model.permissions = permissions(false, true);
    assert_eq!(model.screen(), Screen::Permissions);
    model.permissions = permissions(true, false);
    assert_eq!(model.screen(), Screen::Starting);
    model.service_connected();
    model.apply(FrontendEvent::CaptureStatus(Switch::Disabled), now);
    assert_eq!(model.screen(), Screen::Permissions);
    // the page explains it, but not that the service is gone
    let later = now + Duration::from_secs(9);
    assert_eq!(model.problem(later), Some(Problem::CaptureOff));
    assert_eq!(model.banner(later), None);
    model.service_stopped(Stop::Gone, now);
    let gone = Some(Problem::ServiceStopped(Stop::Gone));
    model.permissions = permissions(false, true);
    assert_eq!(model.screen(), Screen::Permissions);
    assert_eq!(model.banner(later), gone);
    model.permissions = permissions(true, false);
    model.service_connected();
    model.apply(FrontendEvent::CaptureStatus(Switch::Enabled), now);
    assert_eq!(model.screen(), Screen::Starting);
    model.apply(FrontendEvent::Enumerate(vec![]), now);
    assert_eq!(model.screen(), Screen::NoDevices);

    let mut test = Test::new();
    assert_eq!(test.model.screen(), Screen::Desk);
    test.model.page = Page::Settings;
    assert_eq!(test.model.screen(), Screen::Settings);
}

#[test]
fn names() {
    let mut test = Test::new();
    assert_eq!(test.model.name(0), "studio");
    let mut nameless = client("", "10.0.0.1", Right);
    nameless.0.hostname = None;
    nameless.0.fix_ips = vec![ip("10.0.0.1")];
    test.state(0, nameless);
    assert_eq!(test.model.name(0), "10.0.0.1");
    let a = fingerprint("aa");
    test.apply(FrontendEvent::AuthorizedUpdated(
        [(a.clone(), "Studio Mac".into())].into(),
    ));
    let entered = FrontendEvent::DeviceEntered {
        fingerprint: a,
        addr: addr("10.0.0.1"),
        pos: Left,
    };
    assert_eq!(
        test.apply(entered),
        [Effect::Toast(Toast::PeerEntered("Studio Mac".into()))]
    );
    assert_eq!(test.model.name(0), "Studio Mac");
    assert_eq!(
        test.apply(FrontendEvent::IncomingDisconnected(addr("10.0.0.3"))),
        [Effect::Toast(Toast::PeerDisconnected("10.0.0.3".into()))]
    );
    assert_eq!(
        test.apply(FrontendEvent::Error("no".into())),
        [Effect::Toast(Toast::Error("no".into()))]
    );
}
