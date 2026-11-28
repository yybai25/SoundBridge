use super::notifications::{ToastAction, toast_activation, toast_xml};
use super::tray::{TrayEvent, callback_event, tooltip};
use windows::Win32::UI::WindowsAndMessaging::{WM_CONTEXTMENU, WM_USER};

#[test]
fn tray_pointer_coordinates_can_be_on_a_negative_monitor() {
    let point = 0xffe2_ff88; // (-120, -30)
    assert_eq!(
        callback_event(point, WM_CONTEXTMENU),
        Some(TrayEvent::Menu(-120, -30))
    );
    assert_eq!(callback_event(0, WM_USER + 1), Some(TrayEvent::Invoked));
}

#[test]
fn tray_tooltip_ends_at_a_character_boundary_with_room_for_nul() {
    let text = format!("{}🎵x", "a".repeat(126));
    let result = tooltip(&text);
    assert_eq!(String::from_utf16(&result[..126]).unwrap(), "a".repeat(126));
    assert_eq!(result[126..], [0; 2]);
}

#[test]
fn notification_buttons_can_only_select_an_exact_device_tag() {
    assert_eq!(
        toast_activation("soundbridge-toast:open"),
        Some(ToastAction::Open)
    );
    assert_eq!(
        toast_activation("soundbridge-toast:disconnect/0123456789ABCDEF"),
        Some(ToastAction::Disconnect("0123456789ABCDEF".into()))
    );
    assert_eq!(toast_activation("soundbridge-toast:disconnect/"), None);
    assert_eq!(
        toast_activation("soundbridge-toast:disconnect/0123456789ABCDEF --exit"),
        None
    );
    assert_eq!(toast_activation("soundbridge-toast:quit"), None);
}

#[test]
fn toast_escapes_names_and_only_connected_toasts_offer_disconnect() {
    let connected = toast_xml(
        "0123456789ABCDEF",
        "Alice & Bob's <phone>",
        "body",
        Some("断开"),
    );
    assert!(connected.contains("Alice &amp; Bob&apos;s &lt;phone&gt;"));
    assert!(connected.contains(r#"arguments="soundbridge-toast:disconnect/0123456789ABCDEF""#));
    let hint = toast_xml("first-run", "SoundBridge", "tray", None);
    assert!(hint.contains(r#"launch="soundbridge-toast:open""#));
    assert!(!hint.contains("<actions>"));
}
