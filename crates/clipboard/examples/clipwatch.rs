// watch loop sanity: external Set-Clipboard should fire the callback.
fn main() {
    let state = pt_clipboard::SyncState::new();
    println!("watching — set clipboard from another process now");
    pt_clipboard::watch(&state, |t| {
        println!("CHANGED: {t:?}");
        true
    });
}
