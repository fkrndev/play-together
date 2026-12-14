//! List gamepads as gilrs sees them, with live state. For diagnosing pad
//! enumeration on this box.
fn main() {
    let mut gilrs = gilrs::Gilrs::new().unwrap();
    loop {
        while let Some(ev) = gilrs.next_event() {
            println!("event {:?} id={:?}", ev.event, usize::from(ev.id));
        }
        for (i, (id, p)) in gilrs.gamepads().enumerate() {
            println!(
                "i={} id={:?} name={:?} connected={} lx={:.3} lt={:.3} a={}",
                i,
                usize::from(id),
                p.name(),
                p.is_connected(),
                p.value(gilrs::Axis::LeftStickX),
                p.value(gilrs::Axis::LeftZ),
                p.is_pressed(gilrs::Button::South),
            );
        }
        println!("---");
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}
