use super::notifications::{ToastAction, toast_activation, toast_xml};
use super::tray::tooltip;

#[test]
fn tray_tooltip_ends_at_a_character_boundary_with_room_for_nul() {
    let text = format!("{}🎵x", "a".repeat(126));
    assert_eq!(tooltip(text), "a".repeat(126));
    assert_eq!(tooltip("x\0y".into()), "x");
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
