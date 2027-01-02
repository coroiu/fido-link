//! The clickable window. The firmware runs on its own thread in real time, so
//! that the screen updates while it waits on the PMU, as on the device.

use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use bridge_core::ctaphid::{Command, Fragmenter};
use embedded_graphics::geometry::Point;
use key_unit_logic::input::{Button, Touch};
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Scale, Window, WindowOptions};

use crate::png_file;
use crate::request;
use crate::sim::{blank_pixels, lit, lock, Clock, Image, Sim, Wifi, World, HEIGHT, WIDTH};

pub const KEYS: &str = "\
mouse     touch
1         GPIO12 button (power)
2         GPIO16 button (demo)
3         BOOT button (hold 3 s: developer mode)
U         an update arrives over WiFi
N         network task stuck
C         cable powering the port
Y         YubiKey in the port
T         touch the YubiKey
M         YubiKey stops answering requests
F         5V boost fault
I         PMU not answering
S         5V stuck on
W         WiFi off / down / up
Up, Down  battery voltage
Left, Right  less, more light on the sensor
R         reset
G         the computer asks for a sign-in
H         the computer asks for a registration
P         save a screenshot
Esc       quit";

pub fn run(double: bool) -> Result<(), Box<dyn Error>> {
    let world: Arc<Mutex<World>> = Arc::default();
    {
        // Paired, and a YubiKey that wants its touch, so that the live scenes
        // show.
        let mut world = lock(&world);
        world.key_pairing.pair();
        world.dongle_pairing.pair();
        world.key_waits = true;
    }
    let pixels = blank_pixels();
    let options = WindowOptions {
        scale: if double { Scale::X2 } else { Scale::X1 },
        ..WindowOptions::default()
    };
    let mut window = Window::new("fido-link key unit", WIDTH, HEIGHT, options)?;
    window.set_target_fps(60);

    let (sim_world, sim_pixels) = (world.clone(), pixels.clone());
    thread::spawn(move || {
        let mut sim = Sim::new(sim_world, sim_pixels, Clock::real());
        loop {
            let wait = sim.step();
            sim.clock.sleep(wait);
        }
    });

    println!("{KEYS}");
    let mut finger: Option<Point> = None;
    let mut title = String::new();
    let mut shots = 0;
    while window.is_open() && !window.is_key_down(Key::Escape) {
        let mouse = window
            .get_mouse_pos(MouseMode::Clamp)
            .map(|(x, y)| Point::new(x as i32, y as i32));
        let down = window.get_mouse_down(MouseButton::Left);
        let keys = window.get_keys_pressed(KeyRepeat::No);
        {
            let mut world = lock(&world);
            let touch = match (finger, mouse, down) {
                // A contact starts inside the window.
                (None, Some(at), true) if window.get_mouse_pos(MouseMode::Discard).is_some() => {
                    Some(Touch::Down(at))
                }
                (Some(last), Some(at), true) if at != last => Some(Touch::Move(at)),
                (Some(last), at, false) => Some(Touch::Up(at.unwrap_or(last))),
                _ => None,
            };
            if let Some(touch) = touch {
                finger = match touch {
                    Touch::Down(at) | Touch::Move(at) => Some(at),
                    Touch::Up(_) => None,
                };
                world.touches.push_back(touch);
            }
            world.buttons[Button::Power as usize] = window.is_key_down(Key::Key1);
            world.buttons[Button::Demo as usize] = window.is_key_down(Key::Key2);
            world.buttons[Button::Boot as usize] = window.is_key_down(Key::Key3);
            for key in &keys {
                match key {
                    Key::C => world.cable = !world.cable,
                    Key::Y => world.yubikey = !world.yubikey,
                    Key::T => world.key_touched = true,
                    Key::M => world.cbor_mute = !world.cbor_mute,
                    Key::F => world.boost_fault = !world.boost_fault,
                    Key::I => world.i2c_dead = !world.i2c_dead,
                    Key::S => world.stuck_on = !world.stuck_on,
                    Key::W => {
                        world.wifi = match world.wifi {
                            Wifi::Off => Wifi::Down,
                            Wifi::Down => Wifi::Up,
                            Wifi::Up => Wifi::Off,
                        }
                    }
                    Key::Left => world.light /= 4,
                    Key::Right => world.light = world.light.max(16).saturating_mul(4),
                    Key::Up => world.battery_mv = (world.battery_mv + 100).min(4400),
                    Key::Down => {
                        world.battery_mv = world.battery_mv.saturating_sub(100).max(2400);
                    }
                    Key::R => world.reset = true,
                    Key::U => world.image = Image::Installed,
                    Key::N => world.net_stuck = !world.net_stuck,
                    Key::G => send(&mut world, request::assertion("webauthn.io", true)),
                    Key::H => send(&mut world, request::registration("webauthn.io")),
                    _ => {}
                }
            }
        }
        if keys.contains(&Key::P) {
            shots += 1;
            let path = PathBuf::from(format!("target/screenshot-{shots}.png"));
            let percent = lock(&world).backlight;
            png_file::write(&path, &pixels, percent)?;
            println!("wrote {}", path.display());
        }

        let now = describe(&lock(&world));
        if now != title {
            window.set_title(&now);
            title = now;
        }
        // Copied, so that the firmware is not held up while the window draws.
        let percent = lock(&world).backlight;
        let frame: Vec<u32> = lock(&pixels).iter().map(|&p| lit(p, percent)).collect();
        window.update_with_buffer(&frame, WIDTH, HEIGHT)?;
    }
    Ok(())
}

/// Queues one `CTAPHID_CBOR` request from the computer.
fn send<E>(world: &mut World, data: Result<Vec<u8>, E>) {
    let Ok(data) = data else { return };
    if let Ok(reports) = Fragmenter::new(request::CHANNEL, Command::CBOR, &data) {
        world.from_computer.extend(reports);
    }
}

/// The fake states, for the title bar.
fn describe(world: &World) -> String {
    let mut title = format!(
        "5V {} | cable {} | key {} | WiFi {:?} | dev {} | {:?} | {} mV | light {}",
        if world.five_volts() { "ON" } else { "off" },
        if world.cable { "in" } else { "out" },
        if world.yubikey { "in" } else { "out" },
        world.wifi,
        if world.dev_mode { "on" } else { "off" },
        world.image,
        world.battery_mv,
        world.light,
    );
    for (set, name) in [
        (world.boost_fault, "boost fault"),
        (world.i2c_dead, "PMU dead"),
        (world.stuck_on, "stuck on"),
        (world.net_stuck, "net stuck"),
        (world.asleep, "asleep"),
    ] {
        if set {
            title.push_str(" | ");
            title.push_str(name);
        }
    }
    title
}
