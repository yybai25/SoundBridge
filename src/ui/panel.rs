use windows_reactor::{
    Border, Button, ButtonStyle, CheckBox, Component, ComponentContext, EncodedImage, FontWeight,
    Grid, GridLength, HorizontalAlignment, Image, KeyedView, Orientation, ScrollBarVisibility,
    ScrollViewer, Slider, StackPanel, Symbol, SymbolIcon, TextBlock, TextTrimming, TextWrapping,
    ThemeBrush, Thickness, VerticalAlignment, View, ViewContext,
};

use crate::strings::get;

use super::{Action, DeviceRow, Model, PanelWindow, WindowInput, flyout};

const BLUETOOTH: &str = "ms-settings:bluetooth";
const SOUND: &str = "ms-settings:sound";
const PAIR: &str = "ms-settings-connectabledevices:devicediscovery";
const INSET: f64 = 16.0;

pub(crate) struct Panel {
    window: PanelWindow,
}

impl Component for Panel {
    type Input = WindowInput;
    type Message = Action;

    fn create(input: &Self::Input, context: &ComponentContext<Self>) -> Self {
        let window = input.panel_window.clone();
        window.set(context.sender());
        flyout::configure(context);
        Self { window }
    }

    fn update(&mut self, action: Self::Message, context: &ComponentContext<Self>) {
        match action {
            Action::PanelConfigured => return,
            Action::DismissPanel => {
                let _ = context.close_window();
                return;
            }
            Action::OpenUri(_) => {
                let _ = context.close_window();
            }
            _ => {}
        }
        context.input().dispatch(action);
    }

    fn view(&self, input: &Self::Input, context: &mut ViewContext<Self>) -> View {
        context.window_title(get("AppName"));
        context.window_visuals(flyout::visuals(input));
        Grid::new()
            .rows([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .children((
                header(&input.model, context),
                ScrollViewer::new()
                    .grid_row(1)
                    .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
                    .horizontal_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                    .content(body(&input.model, context)),
                footer(context),
            ))
            .into()
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.window.clear();
    }
}

fn header(model: &Model, context: &ViewContext<Panel>) -> Grid {
    let mut online = model.devices.iter().filter(|device| device.connected);
    let subtitle = match (online.next(), online.next()) {
        (None, _) => get("Flyout_Subtitle_Idle").to_owned(),
        (Some(device), None) => get("Flyout_Subtitle_One").replace("{0}", &device.name),
        _ => get("Flyout_Subtitle_Many").replace("{0}", &(online.count() + 2).to_string()),
    };
    Grid::new()
        .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
        .column_spacing(10.0)
        .margin(Thickness::new(INSET, 14.0, INSET, 10.0))
        .children((
            Image::new()
                .source_data(EncodedImage::from_static(include_bytes!(
                    "../../Assets/Logo.png"
                )))
                .width(34.0)
                .height(34.0)
                .vertical_alignment(VerticalAlignment::Center),
            StackPanel::new().grid_column(1).spacing(2.0).children((
                TextBlock::new()
                    .text(get("AppName"))
                    .font_size(18.0)
                    .font_weight(FontWeight::SEMI_BOLD),
                TextBlock::new()
                    .text(subtitle)
                    .font_size(12.0)
                    .text_wrapping(TextWrapping::Wrap)
                    .max_lines(2)
                    .text_trimming(TextTrimming::CharacterEllipsis),
            )),
            Button::new()
                .grid_column(2)
                .vertical_alignment(VerticalAlignment::Center)
                .style(ButtonStyle::Subtle)
                .automation_name(get("Menu_Settings"))
                .content(SymbolIcon::new().symbol(Symbol::Setting))
                .on_click(context.message(Action::Settings)),
        ))
}

fn body(model: &Model, context: &ViewContext<Panel>) -> StackPanel {
    let mut sections = Vec::new();
    if model.bluetooth_off {
        sections.push(KeyedView::new(
            "bluetooth-off",
            notice(
                "BluetoothOffBar.Title",
                "BluetoothOffBar.Message",
                "BluetoothOnButton.Content",
                Action::TurnOnBluetooth,
                ButtonStyle::Accent,
                context,
            ),
        ));
    }
    if model.devices.is_empty() {
        let style = if model.bluetooth_off {
            ButtonStyle::Default
        } else {
            ButtonStyle::Accent
        };
        sections.push(KeyedView::new(
            "no-devices",
            notice(
                "EmptyTitle.Text",
                "EmptyBody.Text",
                "AddDeviceButton.Content",
                Action::OpenUri(PAIR),
                style,
                context,
            ),
        ));
    } else {
        let first_connectable = (!model.bluetooth_off)
            .then(|| {
                model
                    .devices
                    .iter()
                    .position(|device| device.action == get("Action_Connect"))
            })
            .flatten();
        let rows = model.devices.iter().enumerate().map(|(index, device)| {
            KeyedView::new(
                device.id.as_str(),
                device_row(device, first_connectable == Some(index), context),
            )
        });
        sections.push(KeyedView::new(
            "devices",
            StackPanel::new().spacing(6.0).children((
                TextBlock::new()
                    .text(get("PairedHeader.Text"))
                    .font_weight(FontWeight::SEMI_BOLD),
                StackPanel::new().spacing(6.0).keyed_children(rows),
            )),
        ));
    }
    if model.devices.iter().any(|device| device.connected) {
        sections.push(KeyedView::new("volume", volume(model.volume, context)));
    }
    StackPanel::new()
        .margin(Thickness::new(INSET, 0.0, INSET, 2.0))
        .spacing(8.0)
        .keyed_children(sections)
}

fn card(content: impl Into<View>) -> Border {
    Border::new()
        .background(ThemeBrush::CardBackground)
        .border_brush(ThemeBrush::CardStroke)
        .border_thickness(1.0)
        .corner_radius(8.0)
        .padding(Thickness::xy(12.0, 9.0))
        .content(content)
}

fn caption(text: &str) -> TextBlock {
    TextBlock::new()
        .text(text)
        .font_size(12.0)
        .text_wrapping(TextWrapping::Wrap)
}

fn notice(
    title: &str,
    description: &str,
    button: &str,
    action: Action,
    style: ButtonStyle,
    context: &ViewContext<Panel>,
) -> Border {
    card(
        StackPanel::new().spacing(5.0).children((
            TextBlock::new()
                .text(get(title))
                .font_weight(FontWeight::SEMI_BOLD),
            caption(get(description)),
            Button::new()
                .style(style)
                .content(get(button))
                .on_click(context.message(action)),
        )),
    )
}

fn device_row(device: &DeviceRow, accent: bool, context: &ViewContext<Panel>) -> Border {
    let pinned_device_id = device.id.clone();
    let style = if accent {
        ButtonStyle::Accent
    } else {
        ButtonStyle::Default
    };
    card(
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .column_spacing(10.0)
            .children((
                SymbolIcon::new()
                    .symbol(Symbol::CellPhone)
                    .margin(Thickness::new(0.0, 2.0, 0.0, 0.0))
                    .vertical_alignment(VerticalAlignment::Top),
                StackPanel::new().grid_column(1).spacing(2.0).children((
                    TextBlock::new()
                        .text(device.name.as_str())
                        .font_weight(FontWeight::SEMI_BOLD)
                        .text_wrapping(TextWrapping::Wrap)
                        .max_lines(2)
                        .text_trimming(TextTrimming::CharacterEllipsis),
                    caption(&device.status),
                    CheckBox::new()
                        .min_width(0.0)
                        .is_checked(device.pinned)
                        .content(get("AutoConnectHeader.Text"))
                        .on_is_checked_changed(context.callback(move |checked: Option<bool>| {
                            Action::Pin(pinned_device_id.clone(), checked.unwrap_or(false))
                        })),
                )),
                Button::new()
                    .grid_column(2)
                    .vertical_alignment(VerticalAlignment::Center)
                    .style(style)
                    .content(device.action.as_str())
                    .on_click(context.message(Action::ToggleDevice(device.id.clone()))),
            )),
    )
}

fn volume(level: u8, context: &ViewContext<Panel>) -> Border {
    let title = get("PhoneVolumeHeader.Text");
    let symbol = if level == 0 {
        Symbol::Mute
    } else {
        Symbol::Volume
    };
    card(StackPanel::new().spacing(6.0).children((
        TextBlock::new().text(title).font_weight(FontWeight::SEMI_BOLD),
        Grid::new()
            .columns([GridLength::Auto, GridLength::STAR, GridLength::Auto])
            .column_spacing(8.0)
            .children((
                Button::new()
                    .style(ButtonStyle::Subtle)
                    .automation_name(get(
                        "MuteButton.[using:Microsoft.UI.Xaml.Automation]AutomationProperties.Name",
                    ))
                    .content(SymbolIcon::new().symbol(symbol))
                    .on_click(context.message(Action::ToggleMute)),
                Slider::new()
                    .grid_column(1)
                    .vertical_alignment(VerticalAlignment::Center)
                    .minimum(0.0)
                    .maximum(100.0)
                    .step_frequency(1.0)
                    .value(f64::from(level))
                    .automation_name(title)
                    .on_value_changed(
                        context.callback(|value: f64| Action::Volume(value.round().clamp(0.0, 100.0) as u8)),
                    ),
                TextBlock::new()
                    .grid_column(2)
                    .vertical_alignment(VerticalAlignment::Center)
                    .text(format!("{level}%")),
            )),
    )))
}

fn footer(context: &ViewContext<Panel>) -> Grid {
    Grid::new()
        .columns([GridLength::STAR, GridLength::Auto])
        .grid_row(2)
        .margin(Thickness::new(INSET, 10.0, INSET, 12.0))
        .children((
            StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(6.0)
                .children((
                    Button::new()
                        .content(get("FooterBluetooth.Text"))
                        .on_click(context.message(Action::OpenUri(BLUETOOTH))),
                    Button::new()
                        .content(get("FooterSound.Text"))
                        .on_click(context.message(Action::OpenUri(SOUND))),
                )),
            Button::new()
                .grid_column(1)
                .horizontal_alignment(HorizontalAlignment::Right)
                .content(get("Menu_Exit"))
                .on_click(context.message(Action::Exit)),
        ))
}
