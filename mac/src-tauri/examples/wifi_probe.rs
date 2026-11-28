//! Read-only check of the macOS Wi-Fi backend fastlane uses. Changes nothing.
use clipsync_lib::plugins::fastlane::{MacWifi, Wifi};
fn main() {
    let w = MacWifi;
    let dev = w.interface();
    println!("interface: {dev:?}");
    if let Some(d) = dev {
        println!("powered:   {}", w.powered(&d));
        println!("router:    {:?}", w.router(&d));
        println!("address:   {:?}", w.address(&d));
        println!("link:      {:?}", w.link_info(&d));
        println!("rx bytes:  {:?}", w.rx_bytes(&d));
    }
}
