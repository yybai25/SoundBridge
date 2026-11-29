use windows_reactor::{
    Border, Button, ButtonStyle, Component, ComponentContext, CornerRadius, FontIcon, FontWeight,
    Grid, GridLength, HorizontalAlignment, InfoBar, InfoBarSeverity, IntoViews, RadioButtons,
    ScrollBarVisibility, ScrollViewer, StackPanel, SystemBackdrop, TextBlock, TextBox,
    TextWrapping, ThemeBrush, Thickness, ToggleSwitch, VerticalAlignment, View, ViewContext,
    WindowConstraints, WindowVisuals,
};

use crate::strings::get;

use super::{Action, WindowInput, window_theme};

const BLUETOOTH_URI: &str = "ms-settings:bluetooth";
const CREDIT_URI: &str = "https://github.com/ysc3839/AudioPlaybackConnector";
const COMMANDS: &str = concat!(
    "SoundBridge.exe --open\r\n",
    "SoundBridge.exe --connect \"vivo X200\"\r\n",
    "SoundBridge.exe --disconnect [\"vivo X200\"]\r\n",
    "SoundBridge.exe --exit\r\n",
    "SoundBridge.exe --background",
);
const THEMES: [(&str, &str); 3] = [
    ("System", "ThemeSystem.Content"),
    ("Light", "ThemeLight.Content"),
    ("Dark", "ThemeDark.Content"),
];

pub(crate) struct SettingsPage {
    dismissed_notice: Option<String>,
}

#[derive(Clone)]
pub(crate) enum SettingsMessage {
    Action(Action),
    ThemeSelected(Option<usize>),
    DismissNotice,
}

impl Component for SettingsPage {
    type Input = WindowInput;
    type Message = SettingsMessage;

    fn create(input: &WindowInput, _: &ComponentContext<Self>) -> Self {
        Self {
            dismissed_notice: (!input.model.absolute_message.is_empty())
                .then(|| input.model.absolute_message.clone()),
        }
    }

    fn input_changed(&mut self, input: &WindowInput, _: &ComponentContext<Self>) {
        if input.model.absolute_message.is_empty() {
            self.dismissed_notice = None;
        }
    }

    fn update(&mut self, message: SettingsMessage, context: &ComponentContext<Self>) {
        let input = context.input();
        match message {
            SettingsMessage::Action(action) => input.dispatch(action),
            SettingsMessage::ThemeSelected(index) => {
                if let Some((theme, _)) = index.and_then(|index| THEMES.get(index))
                    && input.model.theme.as_str() != *theme
                {
                    input.dispatch(Action::Theme(theme));
                }
            }
            SettingsMessage::DismissNotice => {
                self.dismissed_notice = Some(input.model.absolute_message.clone());
            }
        }
    }

    fn view(&self, input: &WindowInput, context: &mut ViewContext<Self>) -> View {
        context.window_title(get("SettingsWindowTitle.Text"));
        context.window_visuals(
            WindowVisuals::new()
                .client_size(740.0, 690.0)
                .constraints(WindowConstraints {
                    min_width: Some(415.0),
                    min_height: Some(260.0),
                    ..Default::default()
                })
                .backdrop(SystemBackdrop::Mica)
                .icon(input.window_icon.to_string_lossy().as_ref())
                .theme(window_theme(&input.model.theme)),
        );

        ScrollViewer::new()
            .automation_id("SoundBridgeSettingsScroll")
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .content(
                StackPanel::new()
                    .horizontal_alignment(HorizontalAlignment::Stretch)
                    .margin(Thickness::new(24.0, 18.0, 24.0, 24.0))
                    .spacing(18.0)
                    .children((
                        TextBlock::new()
                            .text(get("SettingsHeading.Text"))
                            .font_size(30.0)
                            .font_weight(FontWeight::SEMI_BOLD),
                        self.general(input, context),
                        self.volume(input, context),
                        section(
                            "DevicesHeader.Text",
                            (
                                card(summary(
                                    "\u{e718}",
                                    get("AutoConnectHeader.Text"),
                                    get("AutoConnectDescription.Text"),
                                )),
                                link(
                                    "\u{e702}",
                                    "BluetoothHeader.Text",
                                    "BluetoothDescription.Text",
                                    BLUETOOTH_URI,
                                    context,
                                ),
                            ),
                        ),
                        help(),
                        section(
                            "AboutHeader.Text",
                            (
                                card(summary(
                                    "\u{e946}",
                                    get("AppName"),
                                    env!("CARGO_PKG_VERSION"),
                                )),
                                link(
                                    "\u{e8a7}",
                                    "CreditHeader.Text",
                                    "CreditDescription.Text",
                                    CREDIT_URI,
                                    context,
                                ),
                            ),
                        ),
                    )),
            )
            .into()
    }
}

impl SettingsPage {
    fn general(&self, input: &WindowInput, context: &ViewContext<Self>) -> View {
        let model = &input.model;
        let selected = THEMES
            .iter()
            .position(|(theme, _)| model.theme.as_str() == *theme)
            .unwrap_or_default();

        section(
            "GeneralHeader.Text",
            (
                toggle(
                    "\u{e7e8}",
                    ("StartupHeader.Text", "StartupDescription.Text"),
                    model.startup,
                    Action::Startup,
                    context,
                ),
                toggle(
                    "\u{e81c}",
                    ("RestoreHeader.Text", "RestoreDescription.Text"),
                    model.restore,
                    Action::Restore,
                    context,
                ),
                toggle(
                    "\u{ea8f}",
                    ("NotifyHeader.Text", "NotifyDescription.Text"),
                    model.notifications,
                    Action::Notifications,
                    context,
                ),
                card(
                    StackPanel::new().spacing(6.0).children((
                        summary(
                            "\u{e790}",
                            get("ThemeHeader.Text"),
                            get("ThemeDescription.Text"),
                        ),
                        // Native ComboBox changes its selection on wheel input while focused.
                        RadioButtons::new()
                            .automation_id("SoundBridgeAppTheme")
                            .automation_name(get("ThemeHeader.Text"))
                            .margin(Thickness::new(32.0, 0.0, 0.0, 0.0))
                            .items_source(THEMES.map(|(_, label)| get(label)))
                            .max_columns(3)
                            .selected_index(selected)
                            .on_selection_changed(context.callback(SettingsMessage::ThemeSelected)),
                    )),
                ),
            ),
        )
    }

    fn volume(&self, input: &WindowInput, context: &ViewContext<Self>) -> View {
        let model = &input.model;
        let (state, label) = if model.absolute_disabled {
            ("AbsoluteVolume_StateOff", "AbsoluteVolume_Restore")
        } else {
            ("AbsoluteVolume_StateOn", "AbsoluteVolume_Disable")
        };
        let show_notice = !model.absolute_message.is_empty()
            && self.dismissed_notice.as_deref() != Some(model.absolute_message.as_str());
        let severity = if model.absolute_message == get("AbsoluteVolume_Failed") {
            InfoBarSeverity::Error
        } else {
            InfoBarSeverity::Success
        };
        section(
            "VolumeHeader.Text",
            (
                toggle(
                    "\u{e767}",
                    ("LockVolumeHeader.Text", "LockVolumeDescription.Text"),
                    model.lock_volume,
                    Action::LockVolume,
                    context,
                ),
                card(
                    StackPanel::new().spacing(8.0).children((
                        summary(
                            "\u{e702}",
                            get("AbsoluteVolumeHeader.Text"),
                            get("AbsoluteVolumeDescription.Text"),
                        ),
                        Grid::new()
                            .margin(Thickness::new(32.0, 0.0, 0.0, 0.0))
                            .columns([GridLength::STAR, GridLength::Auto])
                            .column_spacing(12.0)
                            .children((
                                description(get(state))
                                    .vertical_alignment(VerticalAlignment::Center),
                                Button::new()
                                    .grid_column(1)
                                    .on_click(
                                        context.message(SettingsMessage::Action(
                                            Action::ToggleAbsolute,
                                        )),
                                    )
                                    .content(get(label)),
                            )),
                        InfoBar::new()
                            .severity(severity)
                            .message(&model.absolute_message)
                            .is_open(show_notice)
                            .is_closable(true)
                            .on_closed(context.message(SettingsMessage::DismissNotice)),
                    )),
                ),
            ),
        )
    }
}

fn section(title: &str, contents: impl IntoViews) -> View {
    StackPanel::new()
        .spacing(8.0)
        .children((
            TextBlock::new()
                .text(get(title))
                .font_size(16.0)
                .font_weight(FontWeight::SEMI_BOLD),
            StackPanel::new().spacing(4.0).children(contents),
        ))
        .into()
}

fn card(content: impl Into<View>) -> Border {
    Border::new()
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(Thickness::uniform(1.0))
        .corner_radius(CornerRadius::uniform(8.0))
        .padding(Thickness::xy(14.0, 12.0))
        .content(content)
}

fn description(text: &str) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(13.0)
        .opacity(0.78)
        .text_wrapping(TextWrapping::Wrap)
}

fn summary(icon: &str, title: &str, detail: &str) -> Grid {
    Grid::new()
        .columns([GridLength::Pixel(20.0), GridLength::STAR])
        .column_spacing(12.0)
        .children((
            FontIcon::new()
                .glyph(icon)
                .font_size(18.0)
                .vertical_alignment(VerticalAlignment::Top)
                .margin(Thickness::new(0.0, 2.0, 0.0, 0.0)),
            StackPanel::new().grid_column(1).spacing(3.0).children((
                TextBlock::new()
                    .text(title)
                    .text_wrapping(TextWrapping::Wrap),
                description(detail),
            )),
        ))
}

fn toggle(
    icon: &str,
    (title, detail): (&str, &str),
    value: bool,
    action: fn(bool) -> Action,
    context: &ViewContext<SettingsPage>,
) -> Border {
    card(
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                summary(icon, get(title), get(detail)),
                ToggleSwitch::new()
                    .automation_name(get(title))
                    .grid_column(1)
                    // Let the Auto column fit the native switch and its state label.
                    .min_width(0.0)
                    .horizontal_alignment(HorizontalAlignment::Right)
                    .vertical_alignment(VerticalAlignment::Center)
                    .is_on(value)
                    .on_toggled(
                        context.callback(move |value| SettingsMessage::Action(action(value))),
                    ),
            )),
    )
}

fn link(
    icon: &str,
    title: &str,
    detail: &str,
    uri: &'static str,
    context: &ViewContext<SettingsPage>,
) -> Border {
    card(
        Grid::new()
            .columns([GridLength::STAR, GridLength::Auto])
            .column_spacing(12.0)
            .children((
                summary(icon, get(title), get(detail)),
                Button::new()
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .automation_name(get(title))
                    .style(ButtonStyle::Subtle)
                    .on_click(context.message(SettingsMessage::Action(Action::OpenUri(uri))))
                    .content(FontIcon::new().glyph("\u{e8a7}").font_size(16.0)),
            )),
    )
}

fn help() -> View {
    section(
        "HelpHeader.Text",
        (
            card(StackPanel::new().spacing(6.0).children((
                TextBlock::new().text(get("TipsHeader.Text")),
                description(get("Tip1.Text")),
                description(get("Tip2.Text")),
                description(get("Tip3.Text")),
                description(get("Tip4.Text")),
                description(get("Tip5.Text")),
            ))),
            card(
                StackPanel::new().spacing(8.0).children((
                    summary(
                        "\u{e756}",
                        get("CommandLineHeader.Text"),
                        get("CommandLineDescription.Text"),
                    ),
                    TextBox::new()
                        .automation_name(get("CommandLineHeader.Text"))
                        .text(COMMANDS)
                        .accepts_return(true)
                        .is_read_only(true)
                        .text_wrapping(TextWrapping::Wrap),
                )),
            ),
        ),
    )
}
