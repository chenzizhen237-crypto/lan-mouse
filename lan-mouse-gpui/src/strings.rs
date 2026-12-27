//! Every text of the interface, in Chinese and English.

use lan_mouse_ipc::{Position, layout::Rect};

use crate::{
    model::{CheckKind, Failure, PeerVersion, Problem, Status, Stop, Toast},
    release_bind::Side,
    validate::InputError,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Lang {
    Zh,
    #[default]
    En,
}

impl Lang {
    pub fn of_system() -> Self {
        sys_locale::get_locale().map_or(Self::En, |locale| Self::from_locale(&locale))
    }

    pub fn from_locale(locale: &str) -> Self {
        match locale.split(['-', '_']).next() {
            Some("zh") => Self::Zh,
            _ => Self::En,
        }
    }

    /// The matching language of the component library.
    pub fn locale(self) -> &'static str {
        match self {
            Self::Zh => "zh-CN",
            Self::En => "en",
        }
    }
}

macro_rules! texts {
    ($($name:ident: $zh:expr, $en:expr;)*) => {
        impl Lang {
            $(pub fn $name(self) -> &'static str {
                match self {
                    Self::Zh => $zh,
                    Self::En => $en,
                }
            })*

            #[cfg(test)]
            fn all(self) -> Vec<&'static str> {
                vec![$(self.$name()),*]
            }
        }
    };
}

/// What this device is called in a sentence. Chinese text needs a space after
/// a Latin word, but not before punctuation.
const HERE_ZH: &str = if cfg!(target_os = "macos") {
    "这台 Mac"
} else {
    "这台电脑"
};
const HERE_ZH_SPACED: &str = if cfg!(target_os = "macos") {
    "这台 Mac "
} else {
    "这台电脑"
};
const HERE_EN: &str = if cfg!(target_os = "macos") {
    "this Mac"
} else {
    "this computer"
};

texts! {
    settings: "设置", "Settings";
    back: "返回", "Back";
    cancel: "取消", "Cancel";
    save: "保存", "Save";
    remove: "移除", "Remove";
    change: "更改", "Change";
    starting: "正在启动…", "Starting…";

    // desk
    here: "键鼠在这里", "Input is here";
    local: "本机", "This device";
    local_here: "本机，键鼠在这里", "This device, input is here";
    take_back: "拿回键鼠", "Take Back Input";
    no_release_bind: "可以随时从这里或菜单栏拿回键鼠", "Take the input back here or from the menu bar at any time";
    desk: "设备位置", "Device positions";
    card_hint: "可以拖动，也可以用方向键移动", "Drag it or use the arrow keys to move it";
    other_display: "本机的另一个屏幕", "Another display of this device";
    arrange_hint: "把屏幕拖到和桌上一样的位置。光标只从相接的地方过去。",
        "Drag the screens to where they are on your desk. The pointer crosses where they touch.";
    arrange_hint_side: "把屏幕拖到和桌上一样的位置。光标从整条边都能过去。",
        "Drag the screens to where they are on your desk. The pointer crosses at the whole side.";

    // details
    enabled: "启用", "Enabled";
    left: "左边", "Left";
    right: "右边", "Right";
    top: "上面", "Above";
    bottom: "下面", "Below";
    address: "地址", "Address";
    system: "系统", "System";
    displays: "屏幕", "Displays";
    version: "版本", "Version";
    mutual_trust: "互相信任", "Mutual trust";
    yes: "是", "Yes";
    advanced: "高级选项", "Advanced";
    checks: "检查结果", "Checks";
    look_up_again: "重新查找地址", "Look Up Again";
    change_address: "更改地址", "Change Address";
    review_peer: "查看被拒绝的设备", "Review Rejected Device";
    copy_fingerprint: "复制指纹", "Copy Fingerprint";

    // advanced
    host: "主机名或 IP", "Host name or IP";
    host_example: "例如 192.168.1.20", "e.g. 192.168.1.20";
    port: "端口", "Port";
    command_empty: "留空则不运行", "Leave empty to run nothing";

    // permissions
    permissions_title: "先允许 Lan Mouse 使用键盘和鼠标", "Let Lan Mouse use the keyboard and mouse";
    permissions_text: "需要两项系统权限。按键只会加密发给你信任的设备。",
        "Two system permissions are needed. Your input is encrypted and only sent to devices you trust.";
    accessibility: "辅助功能", "Accessibility";
    accessibility_why: "移动另一台机器的光标、按下按键", "Move the cursor and press keys";
    input_monitoring: "输入监控", "Input Monitoring";
    input_monitoring_why: "读取本机的键盘和鼠标", "Read the keyboard and mouse of this device";
    allowed: "已允许", "Allowed";
    open_system_settings: "打开系统设置", "Open System Settings";
    permissions_continue: "打开开关后回到这里，会自动继续。", "Turn on the switch and come back. This page continues by itself.";

    // no devices
    empty_title: "添加要共用键鼠的电脑", "Add a computer to share the input with";
    empty_text: "请先在那台电脑上打开 Lan Mouse，并连到同一个网络。",
        "Open Lan Mouse on that computer first and connect it to the same network.";
    empty_nearby_title: "选一台要共用键鼠的电脑", "Choose a computer to share the input with";
    not_listed: "没看到？", "Not listed?";
    enter_address: "手动填写地址", "Enter an Address";

    // add a device
    add_device: "添加设备", "Add Device";
    nearby: "附近的设备", "Nearby devices";
    manual: "手动填写", "Enter an address";
    connect: "连接", "Connect";
    pair: "配对", "Pair";

    // pairing with a code
    code_different: "不一样", "Different";
    code_same: "一样，完成配对", "Same, Finish Pairing";

    // trust
    trust_title: "有设备想连接这台电脑", "A device wants to connect";
    trust_text: "它还不在信任名单里，所以连接被拒绝。请在那台电脑的设置里查看本机指纹，确认和下面完全一样。",
        "It is not trusted yet, so the connection was rejected. Look up the fingerprint in the settings of that computer and make sure it is the same.";
    trust_risk: "信任后，那台电脑可以控制这台电脑。如果指纹不一样，请不要继续。",
        "A trusted computer can control this one. Do not continue if the fingerprint is different.";
    trust: "信任这台设备", "Trust This Device";
    not_now: "先不信任", "Not Now";
    add_fingerprint: "添加指纹", "Add Fingerprint";
    add_fingerprint_text: "填写那台电脑设置里显示的指纹，它就能连接这台电脑。",
        "Enter the fingerprint shown in the settings of that computer to let it connect.";
    fingerprint: "指纹", "Fingerprint";
    name: "名称", "Name";
    name_example: "例如 书房的电脑", "e.g. Office computer";

    // settings
    general: "通用", "General";
    launch_at_login: "开机自动启动", "Launch at login";
    login_needs_approval: "需要在系统设置的“登录项”里允许", "Needs to be allowed under Login Items in System Settings";
    release_bind_unknown: "后台程序没有提供", "Not reported by the background program";
    port_text: "两台电脑要能互相访问", "Both computers have to reach each other";
    trusted_devices: "信任的设备", "Trusted devices";
    no_trusted_devices: "还没有信任的设备", "No trusted devices yet";
    trusted: "可以连接本机", "May connect";
    unnamed: "未命名", "Unnamed";
    this_device: "本机", "This device";
    open_log: "打开日志", "Open Log";
    fingerprint_copied: "指纹已复制", "Fingerprint copied";

    // release bind
    release_bind_title: "更改拿回键鼠的快捷键", "Change the shortcut to take back the input";
    release_bind_text: "同时按住想用的几个键，松开后确定。区分左右两侧的键。",
        "Hold the keys you want at the same time, then release them. Left and right keys are different.";
    release_bind_few: "至少要两个键", "At least two keys are needed";
    release_bind_field: "新的快捷键", "New shortcut";
    restore_default: "恢复默认", "Restore Default";

    port_title: "更改端口", "Change the Port";
    port_dialog_text: "其他电脑要在这台设备的高级选项里填写同一个端口。",
        "Other computers have to use the same port in the advanced options of this device.";
    remove_trusted_text: "它将不能再连接这台电脑，除非你重新信任它。",
        "It can no longer connect to this computer until you trust it again.";
    remove_device_text: "它的位置、地址和命令都会删除。信任名单不变。",
        "Its position, address and commands are deleted. The trusted devices stay the same.";

    // menu bar
    open_window: "打开 Lan Mouse", "Open Lan Mouse";
    quit: "退出", "Quit";
    input_local: "键鼠在本机", "Input is on this device";
    input_unknown: "Lan Mouse 正在运行", "Lan Mouse is running";
    sharing_stopped: "共享已停止", "Sharing stopped";

    restart: "重新启动", "Restart";
    turn_on: "重新开启", "Turn On";
}

impl Lang {
    /// What is known about the displays of a device.
    pub fn display_size(self, displays: &[Rect]) -> String {
        match (self, displays) {
            (Self::Zh, []) => "大小未知，按 16:9 显示".into(),
            (Self::En, []) => "Size unknown, shown as 16:9".into(),
            (_, [display]) => format!("{} × {}", display.width, display.height),
            (Self::Zh, displays) => format!("{} 个", displays.len()),
            (Self::En, displays) => displays.len().to_string(),
        }
    }

    pub fn command_note(self) -> String {
        match self {
            Self::Zh => format!("命令在{HERE_ZH_SPACED}上运行。"),
            Self::En => format!("Commands run on {HERE_EN}."),
        }
    }

    pub fn side(self, pos: Position) -> &'static str {
        match pos {
            Position::Left => self.left(),
            Position::Right => self.right(),
            Position::Top => self.top(),
            Position::Bottom => self.bottom(),
        }
    }

    pub fn status(self, status: Status) -> &'static str {
        let (zh, en) = match status {
            Status::Off => ("已关闭", "Off"),
            Status::Stopped => ("共享已停止", "Sharing stopped"),
            Status::Here => return self.here(),
            Status::Connected => ("已连接", "Connected"),
            Status::Resolving => ("正在查找地址…", "Looking up address…"),
            Status::NotConnected => ("未连接", "Not connected"),
            Status::NoAddress => ("找不到地址", "Address not found"),
            Status::Blocked => ("不能接收键鼠", "Cannot receive input"),
            Status::NotTrustedByPeer | Status::PeerNotTrusted => {
                ("还没有互相信任", "Not trusted yet")
            }
            Status::NoAnswer => ("没有回应", "No answer"),
        };
        self.pick(zh, en)
    }

    fn pick(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }

    /// The status below the name in the details.
    pub fn status_line(self, status: Status, latency_ms: Option<u32>) -> String {
        let text = match status {
            status if status.is_error() && status != Status::Blocked => {
                self.pick("连不上", "Cannot connect")
            }
            status => self.status(status),
        };
        match (self, latency_ms.filter(|_| status == Status::Connected)) {
            (_, None) => text.to_owned(),
            (Self::Zh, Some(ms)) => format!("{text}，延迟 {ms} 毫秒"),
            (Self::En, Some(ms)) => format!("{text}, {ms} ms latency"),
        }
    }

    /// What a status means and what to do about it.
    pub fn explanation(self, status: Status, name: &str, address: &str) -> Option<String> {
        let (zh, en) = match status {
            Status::NotConnected => (
                format!("还没有连上 {name}。请确认它已经开机，并且正在运行 Lan Mouse。"),
                format!(
                    "{name} is not connected yet. Make sure it is on and Lan Mouse is running."
                ),
            ),
            Status::NoAddress if address.is_empty() => (
                format!("还没有填写 {name} 的地址。"),
                "No address has been entered yet.".to_owned(),
            ),
            Status::NoAddress => (
                format!("找不到 {address}。请确认主机名没有写错，并且两台电脑在同一个网络。"),
                format!(
                    "{address} was not found. Check the host name and that both computers are on the same network."
                ),
            ),
            Status::Blocked => (
                format!(
                    "已经连上 {name}，但它不能接收键鼠。请在 {name} 上打开 Lan Mouse，检查系统权限。"
                ),
                format!(
                    "{name} is connected but cannot receive input. Open Lan Mouse on {name} and check its system permissions."
                ),
            ),
            Status::NotTrustedByPeer => (
                format!(
                    "{name} 还没有信任{HERE_ZH}，所以拒绝了连接。请在 {name} 上信任{HERE_ZH_SPACED}的指纹。"
                ),
                format!(
                    "{name} does not trust {HERE_EN} yet and rejected the connection. Trust the fingerprint of {HERE_EN} on {name}."
                ),
            ),
            Status::PeerNotTrusted => (
                format!("{HERE_ZH_SPACED}还没有信任 {name}，所以拒绝了连接。"),
                format!("{HERE_EN} does not trust {name} yet and rejected the connection."),
            ),
            Status::NoAnswer => (
                format!("{name} 没有回应。请确认它已经开机，并且正在运行 Lan Mouse。"),
                format!("{name} does not answer. Make sure it is on and Lan Mouse is running."),
            ),
            _ => return None,
        };
        Some(match self {
            Self::Zh => zh,
            Self::En => sentence(en),
        })
    }

    pub fn check_title(self, kind: CheckKind, name: &str) -> String {
        match (self, kind) {
            (Self::Zh, CheckKind::Address) => "找到地址".into(),
            (Self::En, CheckKind::Address) => "Address found".into(),
            (Self::Zh, CheckKind::Running) => format!("{name} 正在运行 Lan Mouse"),
            (Self::En, CheckKind::Running) => format!("Lan Mouse is running on {name}"),
            (_, CheckKind::Trust) => self.mutual_trust().into(),
            (Self::Zh, CheckKind::Permission) => format!("{name} 的系统权限"),
            (Self::En, CheckKind::Permission) => format!("System permissions of {name}"),
        }
    }

    pub fn unchecked(self, kind: CheckKind) -> &'static str {
        match kind {
            CheckKind::Permission => self.pick("连上后才能检查", "Checked once connected"),
            _ => self.pick("还没有检查", "Not checked"),
        }
    }

    pub fn answered(self, port: u16) -> String {
        match self {
            Self::Zh => format!("端口 {port} 有回应"),
            Self::En => format!("Port {port} answered"),
        }
    }

    pub fn no_answer(self, port: u16) -> String {
        match self {
            Self::Zh => format!("端口 {port} 没有回应"),
            Self::En => format!("Port {port} did not answer"),
        }
    }

    pub fn trust_detail(self, failure: Option<&Failure>, name: &str) -> String {
        match (self, failure) {
            (Self::Zh, Some(Failure::NotTrustedByPeer)) => format!("{name} 的名单里没有{HERE_ZH}"),
            (Self::En, Some(Failure::NotTrustedByPeer)) => {
                sentence(format!("{HERE_EN} is not in the list of {name}"))
            }
            (Self::Zh, Some(Failure::PeerNotTrusted { .. })) => {
                format!("{HERE_ZH_SPACED}的名单里没有 {name}")
            }
            (Self::En, Some(Failure::PeerNotTrusted { .. })) => {
                format!("{name} is not in the list of {HERE_EN}")
            }
            (Self::Zh, _) => "两边都已信任".into(),
            (Self::En, _) => "Both sides trust each other".into(),
        }
    }

    pub fn permission_detail(self, good: bool) -> &'static str {
        if good {
            self.pick("可以接收键鼠", "Can receive input")
        } else {
            self.pick("不能接收键鼠", "Cannot receive input")
        }
    }

    /// A peer was rejected, but nothing says that it is the selected device.
    pub fn maybe_rejected(self, name: &str) -> String {
        match self {
            Self::Zh => format!("刚才拒绝了一台没有信任的设备，可能就是 {name}。"),
            Self::En => {
                format!("A device that is not trusted was just rejected. It may be {name}.")
            }
        }
    }

    pub fn peer_version(self, own: &str, peer: &PeerVersion) -> String {
        match (self, peer) {
            (Self::Zh, PeerVersion::Same) => format!("{own}，和本机一致"),
            (Self::En, PeerVersion::Same) => format!("{own}, same as here"),
            (Self::Zh, PeerVersion::Other(commit)) => format!("{commit}，和本机不同"),
            (Self::En, PeerVersion::Other(commit)) => format!("{commit}, not the same"),
        }
    }

    /// Before the key caps of the release bind.
    pub fn release_hint(self, side: Option<Side>) -> &'static str {
        match side {
            Some(Side::Left) => self.pick(
                "随时拿回键鼠：同时按住左侧的",
                "Take back the input at any time: hold the left",
            ),
            Some(Side::Right) => self.pick(
                "随时拿回键鼠：同时按住右侧的",
                "Take back the input at any time: hold the right",
            ),
            None => self.pick(
                "随时拿回键鼠：同时按住",
                "Take back the input at any time: hold",
            ),
        }
    }

    pub fn release_setting(self, side: Option<Side>) -> &'static str {
        match side {
            Some(Side::Left) => self.pick(
                "同时按住左侧的这几个键",
                "Hold these keys of the left side together",
            ),
            Some(Side::Right) => self.pick(
                "同时按住右侧的这几个键",
                "Hold these keys of the right side together",
            ),
            None => self.pick("同时按住这几个键", "Hold these keys together"),
        }
    }

    /// The text of a key cap that names the side of the keyboard.
    pub fn sided_key(self, side: Option<Side>, symbol: &str) -> String {
        match side {
            Some(Side::Left) => format!("{} {symbol}", self.pick("左", "Left")),
            Some(Side::Right) => format!("{} {symbol}", self.pick("右", "Right")),
            None => symbol.to_owned(),
        }
    }

    pub fn controlling(self, name: &str) -> String {
        match self {
            Self::Zh => format!("键鼠正在控制 {name}"),
            Self::En => format!("Controlling {name}"),
        }
    }

    pub fn input_at(self, name: &str) -> String {
        match self {
            Self::Zh => format!("键鼠在 {name}"),
            Self::En => format!("Input is on {name}"),
        }
    }

    pub fn back_to(self, name: &str) -> String {
        match self {
            Self::Zh => format!("返回 {name}"),
            Self::En => format!("Back to {name}"),
        }
    }

    pub fn enter_command(self, name: &str) -> String {
        match self {
            Self::Zh => format!("进入 {name} 时运行的命令"),
            Self::En => format!("Command to run when entering {name}"),
        }
    }

    pub fn leave_command(self, name: &str) -> String {
        match self {
            Self::Zh => format!("离开 {name} 时运行的命令"),
            Self::En => format!("Command to run when leaving {name}"),
        }
    }

    pub fn pair_title(self, name: &str) -> String {
        match self {
            Self::Zh => format!("和 {name} 配对"),
            Self::En => format!("Pair with {name}"),
        }
    }

    pub fn pair_question(self, name: &str) -> String {
        match self {
            Self::Zh => format!("{name} 的屏幕上也会出现一组数字，和这里的一样吗？"),
            Self::En => format!("{name} shows a number as well. Is it the same as this one?"),
        }
    }

    pub fn pair_note(self, name: &str) -> String {
        match self {
            Self::Zh => format!(
                "配对后，两台电脑可以互相控制。如果数字不一样，可能有人冒充 {name}，请不要继续。"
            ),
            Self::En => format!(
                "Paired computers can control each other. If the numbers are different, someone may be pretending to be {name}. Do not continue."
            ),
        }
    }

    pub fn remove_title(self, name: &str) -> String {
        match self {
            Self::Zh => format!("移除 {name}？"),
            Self::En => format!("Remove {name}?"),
        }
    }

    pub fn app_version(self, version: &str) -> String {
        format!("{} {version}", self.version())
    }

    pub fn card_label(self, name: &str, pos: Option<Position>, status: &str) -> String {
        let side = pos.map_or(self.local(), |pos| self.side(pos));
        match self {
            Self::Zh => format!("{name}，{side}，{status}"),
            Self::En => format!("{name}, {side}, {status}"),
        }
    }

    pub fn problem(self, problem: Problem) -> (&'static str, &'static str) {
        let title = match problem {
            Problem::ServiceStopped(_) => self.pick(
                "共享已停止，本机键鼠可以正常使用",
                "Sharing stopped. The keyboard and mouse work normally",
            ),
            Problem::ServiceMissing => self.pick(
                "后台程序没有运行，暂时不能共用键鼠",
                "The background program is not running, so nothing is shared",
            ),
            Problem::CaptureOff => {
                self.pick("不能控制其他电脑", "Other computers cannot be controlled")
            }
            Problem::EmulationOff => self.pick(
                "其他电脑不能控制这台电脑",
                "Other computers cannot control this one",
            ),
            Problem::BothOff => self.pick("键鼠共用没有开启", "Input sharing is off"),
        };
        let text = match problem {
            Problem::ServiceStopped(Stop::Gone) => self.pick(
                "后台程序没有自动恢复。",
                "The background program did not come back by itself.",
            ),
            Problem::ServiceStopped(Stop::Frozen) => self.pick(
                "后台程序连续几次没有反应，所以不再自动重启。",
                "The background program froze several times and is not restarted automatically.",
            ),
            Problem::ServiceMissing => self.pick("正在自动重新连接。", "Trying to reconnect."),
            Problem::CaptureOff => self.pick(
                "读取键盘和鼠标没有成功。",
                "Reading the keyboard and mouse did not work.",
            ),
            Problem::EmulationOff => self.pick(
                "模拟键盘和鼠标没有成功。",
                "Emulating the keyboard and mouse did not work.",
            ),
            Problem::BothOff => self.pick(
                "读取和模拟键盘、鼠标都没有成功。",
                "Reading and emulating the keyboard and mouse did not work.",
            ),
        };
        (title, text)
    }

    pub fn input_error(self, error: InputError) -> &'static str {
        let (zh, en) = match error {
            InputError::AddressMissing => {
                ("请填写主机名或 IP 地址", "Enter a host name or IP address")
            }
            InputError::AddressInvalid => (
                "不是有效的主机名或 IP 地址",
                "Not a valid host name or IP address",
            ),
            InputError::PortInvalid => ("端口是 1 到 65535 的数字", "Ports are 1 to 65535"),
            InputError::NameMissing => ("请填写名称", "Enter a name"),
            InputError::FingerprintMissing => ("请填写指纹", "Enter the fingerprint"),
            InputError::FingerprintInvalid => (
                "指纹应该是 64 位的 0-9 和 a-f",
                "A fingerprint has 64 digits, 0-9 and a-f",
            ),
            InputError::FingerprintOwn => (
                "这是本机的指纹，请填写另一台电脑的",
                "This is the fingerprint of this device. Enter the one of the other computer",
            ),
        };
        self.pick(zh, en)
    }

    pub fn toast(self, toast: &Toast) -> String {
        match (self, toast) {
            (_, Toast::Error(e)) => e.clone(),
            (Self::Zh, Toast::PortChanged(port)) => format!("端口已改为 {port}"),
            (Self::En, Toast::PortChanged(port)) => format!("The port is now {port}"),
            (Self::Zh, Toast::PortFailed(e)) => format!("端口没有更改：{e}"),
            (Self::En, Toast::PortFailed(e)) => format!("The port was not changed: {e}"),
            (Self::Zh, Toast::PeerConnected(name)) => format!("{name} 已连接到本机"),
            (Self::En, Toast::PeerConnected(name)) => format!("{name} connected to this device"),
            (Self::Zh, Toast::PeerEntered(name)) => format!("{name} 正在控制本机"),
            (Self::En, Toast::PeerEntered(name)) => format!("{name} is controlling this device"),
            (Self::Zh, Toast::PeerDisconnected(name)) => format!("{name} 已断开"),
            (Self::En, Toast::PeerDisconnected(name)) => format!("{name} disconnected"),
            (Self::Zh, Toast::SwitchedOff(name)) => {
                format!("同一侧只能启用一台设备，{name} 已关闭")
            }
            (Self::En, Toast::SwitchedOff(name)) => {
                format!("Only one device can be on at each side. {name} was turned off")
            }
            (Self::Zh, Toast::AddedSwitchedOff) => {
                "四侧都有启用的设备，新设备已添加但没有启用".into()
            }
            (Self::En, Toast::AddedSwitchedOff) => {
                "Every side has a device that is on. The new one was added turned off".into()
            }
            (Self::Zh, Toast::Trusted(name)) => format!("已信任 {name}"),
            (Self::En, Toast::Trusted(name)) => format!("{name} is trusted now"),
        }
    }
}

/// Capitalizes this device at the start, but not the name of another one.
fn sentence(text: String) -> String {
    match text.strip_prefix("this ") {
        Some(rest) if text.starts_with(HERE_EN) => format!("This {rest}"),
        _ => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_follows_the_locale() {
        for locale in ["zh", "zh-Hans-CN", "zh_TW.UTF-8", "zh-HK"] {
            assert_eq!(Lang::from_locale(locale), Lang::Zh, "{locale}");
        }
        for locale in ["en-US", "de-DE", "C", ""] {
            assert_eq!(Lang::from_locale(locale), Lang::En, "{locale}");
        }
    }

    #[test]
    fn every_text_is_translated() {
        for text in Lang::En.all() {
            assert!(!text.is_empty() && text.is_ascii() || text.ends_with('…'));
        }
        for text in Lang::Zh.all() {
            assert!(!text.is_empty() && !text.is_ascii(), "{text}");
        }
    }

    #[test]
    fn names_of_devices_are_not_capitalized() {
        let text = |status| Lang::En.explanation(status, "studio", "").unwrap();
        assert!(text(Status::NotTrustedByPeer).starts_with("studio does not"));
        assert!(text(Status::PeerNotTrusted).starts_with("This "));
    }

    #[test]
    fn explanations_name_the_device() {
        for lang in [Lang::Zh, Lang::En] {
            for status in [
                Status::NotConnected,
                Status::Blocked,
                Status::NotTrustedByPeer,
                Status::PeerNotTrusted,
                Status::NoAnswer,
            ] {
                let text = lang.explanation(status, "studio", "10.0.0.1").unwrap();
                assert!(text.contains("studio"), "{text}");
            }
            assert_eq!(lang.explanation(Status::Connected, "studio", ""), None);
        }
    }
}
