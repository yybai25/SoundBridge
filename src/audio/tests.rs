use super::*;

fn sample(id: &str, name: &str) -> Device {
    Device::new(id.to_owned(), name.to_owned(), false)
}

#[test]
fn lookup_prefers_exact_matches_and_requires_unique_fragments() {
    let devices = [
        sample("a", "Pixel"),
        sample("B", "Pixel Tablet"),
        sample("c", "我的手机"),
    ];
    assert_eq!(find(&devices, "b"), Some(1));
    assert_eq!(find(&devices, "PIXEL"), Some(0));
    assert_eq!(find(&devices, "pix"), None);
    assert_eq!(find(&devices, "able"), Some(1));
    assert_eq!(find(&devices, "手机"), Some(2));
    assert_eq!(find(&devices, "headphones"), None);
}

#[test]
fn failed_auto_attempts_back_off_to_two_minutes() {
    let seconds: Vec<_> = (1..=7).map(|attempt| backoff(attempt).as_secs()).collect();
    assert_eq!(seconds, [10, 20, 40, 80, 120, 120, 120]);
    assert_eq!(backoff(u32::MAX), Duration::from_secs(120));
}

#[test]
fn auto_connect_requires_a_wanted_device_whose_retry_is_due() {
    let now = Instant::now();
    let mut device = sample("id", "phone");
    assert!(!device.should_connect(false, now));
    assert!(device.should_connect(true, now));
    device.auto_connect = true;
    device.retry_at = Some(now + RETRY_INTERVAL);
    assert!(!device.should_connect(false, now));
    assert!(device.should_connect(false, now + RETRY_INTERVAL));
    device.suppressed = true;
    assert!(!device.should_connect(true, now + RETRY_INTERVAL));
    device.suppressed = false;
    device.state = DeviceState::Connecting;
    assert!(!device.should_connect(true, now + RETRY_INTERVAL));
}
