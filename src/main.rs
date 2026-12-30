mod aur;
mod auth;
mod batch;
mod inventory;
#[rustfmt::skip] // Keep the copied kartouche template's code region easy to update upstream.
#[allow(clippy::needless_borrow)] // Upstream template uses this borrow; leave its code region intact.
mod kartouche;
mod known_hosts;
mod picker;
mod results;
mod routines;
mod ssh;
mod ui;
mod update;

use crate::{
    inventory::{default_inventory_path, edit_inventory},
    routines::run_inventory,
    ui::{Color, pretty_menu, stderr_color},
};
use std::{env, path::Path};

fn main() {
    if env::args_os().next().is_some_and(|arg| {
        std::path::Path::new(&arg).file_name() == Some(std::ffi::OsStr::new("ssh-askpass"))
    }) {
        if let Err(err) = auth::askpass() {
            eprintln!("Fleetty SSH authentication: {err}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = run() {
        eprintln!("{}", stderr_color(&format!("Error: {err}"), Color::Red));
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    const USAGE: &str = "usage: fleetty [inventory.toml]\n       fleetty --import-host-keys <verified-known-hosts> [inventory.toml]";
    let mut args = env::args_os().skip(1);
    let explicit = args.next();
    if explicit
        .as_deref()
        .is_some_and(|arg| arg == "--import-host-keys")
    {
        let source = args.next().ok_or(USAGE)?;
        let inventory = args.next();
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        let inventory = match inventory {
            Some(path) => path.into(),
            None => default_inventory_path()?,
        };
        return known_hosts::import(Path::new(&source), &inventory);
    }
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    kartouche::banner(None);
    if let Some(path) = explicit {
        return run_inventory(Path::new(&path));
    }
    let path = default_inventory_path()?;
    loop {
        println!("Inventory: {}", path.display());
        let default = if path.is_file() { 1 } else { 2 };
        match pretty_menu(
            "Fleetty",
            &["Run routines", "Edit inventory", "Exit"],
            Some(default),
        )? {
            1 => return run_inventory(&path),
            2 => edit_inventory(&path)?,
            3 => return Ok(()),
            _ => unreachable!(),
        }
    }
}
