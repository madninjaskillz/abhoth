// The desktop build of the app, for trying it out (`cargo run`); Android starts `run` itself.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    abhoth_mobile_lib::run()
}
