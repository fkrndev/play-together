//! Press/release cycles on a virtual pad so gamepad-capture code (gilrs
//! in pt-client) can be exercised without hardware.
//! Run: `cargo run -p pt-virtual-gamepad --example virtual-pad`

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut pool = pt_virtual_gamepad::PadPool::new();
    println!("plugging virtual pad slot 0 (Ctrl+C to unplug+exit)");
    for i in 0.. {
        let a = i % 2 == 0;
        pool.update(
            0,
            &pt_virtual_gamepad::X360State {
                buttons: if a { 0x1000 } else { 0 },
                left_trigger: if a { 200 } else { 0 },
                lx: 8000,
                ..Default::default()
            },
        )?;
        println!(
            "A={a} LT={} lx=8000 — XInput should see it",
            if a { 200 } else { 0 }
        );
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    Ok(())
}
