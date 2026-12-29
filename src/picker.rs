use crate::{inventory::Host, ui};
use inquire::{
    MultiSelect, Select,
    list_option::ListOption,
    ui::{Color, RenderConfig, StyleSheet, Styled},
    validator::Validation,
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs, io,
    net::IpAddr,
    path::Path,
};

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preset {
    groups: HashSet<String>,
    #[serde(default)]
    exclude: HashSet<IpAddr>,
    reboot: Option<HashSet<IpAddr>>,
}

fn theme() -> RenderConfig<'static> {
    let (pointer, tail) = if env::var("TERM").as_deref() == Ok("linux") {
        (">", "`->")
    } else {
        ("❯", "╰─❯")
    };
    let mut config = RenderConfig::empty()
        .with_prompt_prefix(Styled::new("Search:"))
        .with_answered_prompt_prefix(Styled::new(tail))
        .with_highlighted_option_prefix(Styled::new(pointer))
        .with_selected_checkbox(Styled::new("[x]"))
        .with_unselected_checkbox(Styled::new("[ ]"));
    if ui::colors_enabled() {
        let accent = Color::AnsiValue(244);
        config.highlighted_option_prefix = Styled::new(pointer).with_fg(accent);
        config.help_message = StyleSheet::new().with_fg(accent);
        config.selected_checkbox = Styled::new("[x]").with_fg(Color::LightGreen);
        config.selected_option = Some(StyleSheet::new().with_fg(Color::LightCyan));
    }
    config
}

fn score(query: &str, row: &String, text: &str, index: usize) -> Option<i64> {
    // Fuzzy matches on scattered digits can highlight the wrong IP.
    if !query.is_empty()
        && query
            .bytes()
            .all(|b| b.is_ascii_digit() || b".:".contains(&b))
    {
        return text.contains(query).then_some(1);
    }
    MultiSelect::<String>::DEFAULT_SCORER(query, row, text, index)
}

fn checklist(
    title: &str,
    rows: Vec<String>,
    defaults: &[usize],
    required: bool,
) -> Result<Option<Vec<usize>>, String> {
    ui::menu_title(title);
    let mut prompt = MultiSelect::new("", rows)
        .with_render_config(theme())
        .with_scorer(&score)
        .with_default(defaults)
        .with_help_message("Type to filter · Space toggle · Enter accept · Esc cancel")
        .with_formatter(&|items| format!("{} selected", items.len()));
    if required {
        prompt = prompt.with_validator(|items: &[ListOption<&String>]| {
            Ok(if items.is_empty() {
                Validation::Invalid("Select at least one item".into())
            } else {
                Validation::Valid
            })
        });
    }
    let answer = prompt.raw_prompt_skippable().map_err(|e| e.to_string())?;
    Ok(answer.map(|items| {
        let mut indices: Vec<_> = items.into_iter().map(|item| item.index).collect();
        indices.sort_unstable();
        indices
    }))
}

fn choose_preset(path: &Path, groups: &[&str]) -> Result<Option<Preset>, String> {
    let path = path.with_extension("presets.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(Preset::default())),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut presets: BTreeMap<String, Preset> =
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if presets.is_empty() {
        return Ok(Some(Preset::default()));
    }
    let mut names = vec![String::from("No preset")];
    names.extend(presets.keys().cloned());
    ui::menu_title("Choose preset");
    let Some(choice) = Select::new("", names)
        .with_render_config(theme())
        .raw_prompt_skippable()
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if choice.index == 0 {
        return Ok(Some(Preset::default()));
    }
    let preset = presets.remove(&choice.value).expect("selected preset");
    for group in &preset.groups {
        if !groups.contains(&group.as_str()) {
            return Err(format!("Preset group has no enabled hosts: {group}"));
        }
    }
    Ok(Some(preset))
}

// build_hosts sorts accounts for the same primary IP together.
fn machines<'a>(
    hosts: &'a [Host],
    groups: &HashSet<&str>,
    preset: &Preset,
) -> (Vec<Vec<&'a Host>>, Vec<usize>) {
    let mut machines = Vec::new();
    let mut defaults = Vec::new();
    for accounts in hosts.chunk_by(|a, b| a.address == b.address) {
        let eligible: Vec<_> = accounts
            .iter()
            .filter(|h| h.groups.iter().any(|g| groups.contains(g.as_str())))
            .collect();
        if eligible.is_empty() {
            continue;
        }
        let mut optional = accounts
            .iter()
            .flat_map(|h| &h.groups)
            .filter(|g| g.starts_with('-'))
            .peekable();
        let opt_in = optional.peek().is_none() || optional.any(|g| groups.contains(g.as_str()));
        let ip: IpAddr = accounts[0].address.parse().expect("validated IP");
        if accounts[0].preselect && opt_in && !preset.exclude.contains(&ip) {
            defaults.push(machines.len());
        }
        machines.push(eligible);
    }
    (machines, defaults)
}

pub(crate) fn select<'a>(
    path: &Path,
    hosts: &'a [Host],
) -> Result<Option<(Vec<&'a Host>, Preset)>, String> {
    let groups = ui::group_names(hosts);
    let Some(preset) = choose_preset(path, &groups)? else {
        return Ok(None);
    };
    for ip in preset.exclude.iter().chain(preset.reboot.iter().flatten()) {
        let address = ip.to_string();
        if !hosts.iter().any(|host| host.address == address) {
            return Err(format!("Preset IP is not an enabled primary address: {ip}"));
        }
    }
    let mut defaults = Vec::new();
    let mut labels = Vec::new();
    for (i, &group) in groups.iter().enumerate() {
        if preset.groups.contains(group) {
            defaults.push(i);
        }
        let mut label = group.to_owned();
        if group.starts_with('_') {
            label.push_str("  (priority)");
        }
        if group.ends_with('_') {
            label.push_str("  (personal)");
        }
        if group.starts_with('-') {
            label.push_str("  (optional)");
        }
        labels.push(label);
    }
    let Some(indices) = checklist("1. Choose groups", labels, &defaults, true)? else {
        return Ok(None);
    };
    let selected = indices.into_iter().map(|i| groups[i]).collect();
    let (machines, defaults) = machines(hosts, &selected, &preset);
    let labels = machines
        .iter()
        .map(|accounts| {
            let host = accounts[0];
            let users = accounts
                .iter()
                .map(|h| h.user.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let groups = accounts
                .iter()
                .flat_map(|h| &h.groups)
                .filter(|g| selected.contains(g.as_str()))
                .collect::<BTreeSet<_>>();
            let groups = groups
                .into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let role = if host.priority {
                "  (priority)"
            } else if host.personal {
                "  (personal)"
            } else {
                ""
            };
            format!("{}  {users}  {groups}{role}", host.address)
        })
        .collect();
    let Some(indices) = checklist("2. Choose machines", labels, &defaults, true)? else {
        return Ok(None);
    };
    let chosen = indices
        .into_iter()
        .flat_map(|i| machines[i].iter().copied())
        .collect();
    Ok(Some((chosen, preset)))
}

pub(crate) fn reboots(hosts: &[&Host], preset: &Preset) -> Result<Option<HashSet<String>>, String> {
    let mut allowed = HashSet::new();
    let mut choices = Vec::new();
    let mut defaults = Vec::new();
    for host in hosts {
        if host.priority {
            println!(
                "Priority: {} will reboot if packages change.",
                host.target()
            );
            allowed.insert(host.address.clone());
            continue;
        }
        if preset.reboot_default(host) {
            defaults.push(choices.len());
        }
        choices.push(*host);
    }
    if !choices.is_empty() {
        let labels = choices
            .iter()
            .map(|h| {
                let suffix = if h.personal { "  (personal)" } else { "" };
                format!("{}{suffix}", h.target())
            })
            .collect();
        let Some(indices) = checklist("May reboot if packages change", labels, &defaults, false)?
        else {
            return Ok(None);
        };
        allowed.extend(indices.into_iter().map(|i| choices[i].address.clone()));
    }
    let targets = hosts
        .iter()
        .filter(|h| allowed.contains(&h.address))
        .map(|h| h.address.as_str())
        .collect::<Vec<_>>();
    if targets.is_empty() {
        println!("No update reboots allowed.");
    } else {
        println!("Allowed to reboot if changed: {}", targets.join(", "));
    }
    Ok(Some(allowed))
}

impl Preset {
    fn reboot_default(&self, host: &Host) -> bool {
        self.reboot.as_ref().map_or(!host.personal, |ips| {
            ips.contains(&host.address.parse::<IpAddr>().expect("validated IP"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::build_hosts;

    #[test]
    fn numeric_filters_use_contiguous_digits() {
        let row = String::from("192.0.2.10  admin  servers");
        assert!(score("11", &row, &row, 0).is_none());
        assert!(score(".10", &row, &row, 0).is_some());
        assert!(score("srv", &row, &row, 0).is_some());
    }

    #[test]
    fn overlapping_groups_keep_one_row_and_only_selected_accounts() {
        let hosts = build_hosts(
            &toml::from_str(
                r#"
            [servers]
            "192.0.2.1" = ["admin", "deploy"]
            "192.0.2.2" = "admin"
            [-lab]
            "192.0.2.2" = "guest"
            [pcs]
            "192.0.2.1" = "admin"
            "192.0.2.3" = "owner"
        "#,
            )
            .unwrap(),
        )
        .unwrap();
        let preset = Preset::default();
        let (rows, checked) = machines(&hosts, &HashSet::from(["servers"]), &preset);
        assert_eq!(checked, [0]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 2);
        assert_eq!(rows[1].len(), 1);
        assert_eq!(rows[1][0].user, "admin");
        let (rows, checked) = machines(&hosts, &HashSet::from(["servers", "pcs", "-lab"]), &preset);
        assert_eq!(checked, [0, 1, 2]);
        assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
    }

    #[test]
    fn inventory_preselection_applies_to_every_account_without_hiding_the_machine() {
        let hosts = build_hosts(
            &toml::from_str(
                r#"
                    [servers]
                    "192.0.2.1" = { users = "admin", preselect = true }
                    "192.0.2.2" = "admin"
                    "192.0.2.3" = "admin"
                    "192.0.2.4" = { users = "admin", disabled = true, preselect = true }
                    [pcs]
                    "192.0.2.1" = { users = "owner", fallback_ips = ["192.0.2.5"], preselect = false }
                "#,
            )
            .unwrap(),
        )
        .unwrap();
        let preset: Preset =
            toml::from_str("groups = [\"servers\"]\nexclude = [\"192.0.2.3\"]").unwrap();
        let (rows, checked) = machines(&hosts, &HashSet::from(["servers"]), &preset);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0][0].target(), "admin@192.0.2.1");
        assert_eq!(rows[0][0].fallback_ips, ["192.0.2.5"]);
        assert_eq!(checked, [1]);
        let (rows, checked) = machines(&hosts, &HashSet::from(["pcs"]), &preset);
        assert_eq!(rows[0][0].target(), "owner@192.0.2.1");
        assert!(checked.is_empty());
    }

    #[test]
    fn preset_exclusions_are_editable_and_reboot_list_overrides_defaults() {
        let hosts = build_hosts(
            &toml::from_str(
                r#"
            [servers]
            "192.0.2.1" = "admin"
            [pcs_]
            "192.0.2.2" = "me"
        "#,
            )
            .unwrap(),
        )
        .unwrap();
        let preset: Preset = toml::from_str(
            r#"
            groups = ["servers", "pcs_"]
            exclude = ["192.0.2.1"]
            reboot = ["192.0.2.2"]
        "#,
        )
        .unwrap();
        let (rows, checked) = machines(&hosts, &HashSet::from(["servers", "pcs_"]), &preset);
        assert_eq!(rows.len(), 2);
        assert_eq!(checked, [1]);
        assert!(!preset.reboot_default(&hosts[0]));
        assert!(preset.reboot_default(&hosts[1]));
        assert!(Preset::default().reboot_default(&hosts[0]));
        assert!(!Preset::default().reboot_default(&hosts[1]));
    }
}
