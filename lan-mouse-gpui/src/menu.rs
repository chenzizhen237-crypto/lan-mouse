//! What the menu of the menu bar item contains.

use lan_mouse_ipc::ClientHandle;

use crate::{
    model::{Control, Model, Service, Status},
    release_bind::{common_side, key_caps},
    strings::Lang,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    TakeBack,
    Toggle(ClientHandle, bool),
    Restart,
    Open,
    Settings,
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MenuItem {
    /// where the input is
    State(String),
    Separator,
    Action {
        title: String,
        /// shown at the right
        detail: String,
        checked: bool,
        /// `None` if it cannot be chosen now
        action: Option<Action>,
    },
}

pub fn menu(model: &Model, lang: Lang) -> Vec<MenuItem> {
    let item = |title: &str, action| MenuItem::Action {
        title: title.to_owned(),
        detail: String::new(),
        checked: false,
        action: Some(action),
    };
    let online = model.service == Service::Connected;
    let state = match (model.service, model.control) {
        (Service::Stopped(_), _) => lang.sharing_stopped().to_owned(),
        (Service::Connecting(_), _) => lang.starting().to_owned(),
        (_, Control::Device(handle)) => lang.input_at(&model.name(handle)),
        (_, Control::Local) => lang.input_local().to_owned(),
        (_, Control::Unknown) => lang.input_unknown().to_owned(),
    };
    let mut items = vec![MenuItem::State(state)];
    if matches!(model.service, Service::Stopped(_)) {
        items.push(item(lang.restart(), Action::Restart));
    } else {
        let caps = key_caps(model.release_bind.as_deref().unwrap_or_default());
        // a mix of left and right keys cannot be told in this little space
        let keys: Vec<_> = common_side(&caps)
            .map(|_| caps.into_iter().map(|cap| cap.symbol).collect())
            .unwrap_or_default();
        let away = matches!(model.control, Control::Device(_));
        items.push(MenuItem::Action {
            title: lang.take_back().to_owned(),
            detail: keys.concat(),
            checked: false,
            action: (online && away).then_some(Action::TakeBack),
        });
    }
    if !model.devices.is_empty() {
        items.push(MenuItem::Separator);
    }
    for (&handle, device) in &model.devices {
        let active = device.state.active;
        let status = model.status(handle);
        items.push(MenuItem::Action {
            title: model.name(handle),
            detail: match status {
                Status::Off => String::new(),
                status => lang.status(status).to_owned(),
            },
            checked: active,
            action: online.then_some(Action::Toggle(handle, !active)),
        });
    }
    items.extend([
        MenuItem::Separator,
        item(lang.open_window(), Action::Open),
        item(lang.settings(), Action::Settings),
        item(lang.quit(), Action::Quit),
    ]);
    items
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use lan_mouse_ipc::{ClientConfig, ClientState, DEFAULT_RELEASE_BIND, FrontendEvent};

    use super::*;
    use crate::model::Stop;

    fn actions(items: &[MenuItem]) -> Vec<Action> {
        let action = |item: &MenuItem| match item {
            MenuItem::Action { action, .. } => *action,
            _ => None,
        };
        items.iter().filter_map(action).collect()
    }

    #[test]
    fn follows_the_model() {
        use Action::*;
        let now = Instant::now();
        let mut model = Model::new("mac".into(), "1".into(), [0; 8], now);
        assert_eq!(actions(&menu(&model, Lang::En)), [Open, Settings, Quit]);

        model.service_connected();
        let config = ClientConfig {
            hostname: Some("studio".into()),
            ..Default::default()
        };
        let state = ClientState {
            active: true,
            ..Default::default()
        };
        model.apply(FrontendEvent::Enumerate(vec![(3, config, state)]), now);
        model.apply(
            FrontendEvent::ReleaseBind(DEFAULT_RELEASE_BIND.to_vec()),
            now,
        );
        model.apply(FrontendEvent::ActiveClient(None), now);
        let items = menu(&model, Lang::En);
        assert_eq!(items[0], MenuItem::State("Input is on this device".into()));
        assert_eq!(actions(&items), [Toggle(3, false), Open, Settings, Quit]);

        model.apply(FrontendEvent::ActiveClient(Some(3)), now);
        let items = menu(&model, Lang::En);
        assert_eq!(items[0], MenuItem::State("Input is on studio".into()));
        assert_eq!(actions(&items)[0], TakeBack);
        if cfg!(target_os = "macos") {
            assert!(matches!(&items[1],
                MenuItem::Action { detail, .. } if detail == "⌃⇧⌥⌘"));
        }

        model.service_stopped(Stop::Gone, now);
        let items = menu(&model, Lang::En);
        assert_eq!(items[0], MenuItem::State("Sharing stopped".into()));
        assert_eq!(actions(&items), [Restart, Open, Settings, Quit]);
    }
}
