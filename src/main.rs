use std::collections::{BTreeMap, HashMap, VecDeque};

use chrono::{DateTime, Local};
use zellij_tile::prelude::*;

const PIPE_NAME: &str = "zellij-inbox:notification";
const DEFAULT_MAX_PER_PANE: usize = 10;
const DEFAULT_MAX_TOTAL: usize = 100;

#[derive(Clone, Debug)]
struct Notification {
    id: u64,
    pane_id: u32,
    message: String,
    timestamp: DateTime<Local>,
}

#[derive(Clone, Debug)]
struct PaneDisplayInfo {
    session_name: String,
    tab_name: String,
    tab_position: usize,
    pane_title: String,
    is_plugin: bool,
}

#[derive(Default)]
struct State {
    next_notification_id: u64,
    notifications_by_pane: HashMap<u32, VecDeque<Notification>>,
    notification_order: VecDeque<u64>,
    max_per_pane: usize,
    max_total: usize,
    selected_index: usize,
    pane_info: HashMap<u32, PaneDisplayInfo>,
    error: Option<String>,
}

register_plugin!(State);

impl ZellijPlugin for State {
    fn load(&mut self, configuration: BTreeMap<String, String>) {
        self.max_per_pane = configuration
            .get("max_per_pane")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_PER_PANE);
        self.max_total = configuration
            .get("max_total")
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_MAX_TOTAL);
        subscribe(&[
            EventType::SessionUpdate,
            EventType::Key,
            EventType::ModeUpdate,
        ]);
    }

    fn update(&mut self, event: Event) -> bool {
        match event {
            Event::SessionUpdate(session_infos, _) => {
                self.update_pane_info(session_infos);
                true
            }
            Event::Key(key) => self.handle_key(key),
            Event::ModeUpdate(_) => true,
            Event::PermissionRequestResult(_) => true,
            _ => false,
        }
    }

    fn pipe(&mut self, pipe_message: PipeMessage) -> bool {
        if pipe_message.name != PIPE_NAME {
            return false;
        }
        let pane_id = match pipe_message.args.get("pane_id") {
            Some(value) => match value.parse::<u32>() {
                Ok(id) => id,
                Err(_) => {
                    self.error = Some("pane_id must be u32".to_string());
                    return true;
                }
            },
            None => {
                self.error = Some("pane_id is required".to_string());
                return true;
            }
        };
        let message = pipe_message
            .args
            .get("message")
            .cloned()
            .or(pipe_message.payload)
            .unwrap_or_default();
        if message.is_empty() {
            self.error = Some("message is required".to_string());
            return true;
        }
        let notification = Notification {
            id: self.next_notification_id,
            pane_id,
            message,
            timestamp: Local::now(),
        };
        self.next_notification_id = self.next_notification_id.saturating_add(1);
        self.push_notification(notification);
        true
    }

    fn render(&mut self, rows: usize, cols: usize) {
        if rows <= 1 {
            self.render_compact(cols);
        } else {
            self.render_list(rows, cols);
        }
    }
}

impl State {
    fn handle_key(&mut self, key: KeyWithModifier) -> bool {
        if self.error.is_some() {
            self.error = None;
            return true;
        }
        match key.bare_key {
            BareKey::Down if key.has_no_modifiers() => {
                self.move_selection_down();
                true
            }
            BareKey::Up if key.has_no_modifiers() => {
                self.move_selection_up();
                true
            }
            BareKey::Enter if key.has_no_modifiers() => {
                self.focus_selected_pane();
                true
            }
            BareKey::Esc if key.has_no_modifiers() => {
                hide_self();
                true
            }
            BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => {
                hide_self();
                true
            }
            _ => false,
        }
    }

    fn update_pane_info(&mut self, session_infos: Vec<SessionInfo>) {
        self.pane_info.clear();
        for session in session_infos {
            let session_name = session.name.clone();
            for tab in session.tabs.iter() {
                let tab_position = tab.position;
                let tab_name = tab.name.clone();
                let panes = session
                    .panes
                    .panes
                    .get(&tab_position)
                    .cloned()
                    .unwrap_or_default();
                for pane in panes {
                    if !pane.is_selectable {
                        continue;
                    }
                    let entry = self
                        .pane_info
                        .entry(pane.id)
                        .or_insert_with(|| PaneDisplayInfo {
                            session_name: session_name.clone(),
                            tab_name: tab_name.clone(),
                            tab_position,
                            pane_title: pane.title.clone(),
                            is_plugin: pane.is_plugin,
                        });
                    if entry.is_plugin && !pane.is_plugin {
                        entry.session_name = session_name.clone();
                        entry.tab_name = tab_name.clone();
                        entry.tab_position = tab_position;
                        entry.pane_title = pane.title.clone();
                        entry.is_plugin = pane.is_plugin;
                    }
                }
            }
        }
    }

    fn push_notification(&mut self, notification: Notification) {
        let mut removed_ids = Vec::new();
        {
            let entry = self
                .notifications_by_pane
                .entry(notification.pane_id)
                .or_insert_with(VecDeque::new);
            entry.push_back(notification.clone());
            while entry.len() > self.max_per_pane {
                if let Some(removed) = entry.pop_front() {
                    removed_ids.push(removed.id);
                }
            }
        } // release mutable borrow on notifications_by_pane here

        for id in removed_ids {
            self.remove_from_order(id);
        }

        self.notification_order.push_back(notification.id);
        self.trim_total_notifications();
        self.clamp_selection();
    }

    fn trim_total_notifications(&mut self) {
        while self.total_notifications() > self.max_total {
            if let Some(id) = self.notification_order.pop_front() {
                self.remove_notification_by_id(id);
            } else {
                break;
            }
        }
    }

    fn remove_notification_by_id(&mut self, id: u64) {
        for entry in self.notifications_by_pane.values_mut() {
            if let Some(pos) = entry.iter().position(|n| n.id == id) {
                entry.remove(pos);
                break;
            }
        }
    }

    fn remove_from_order(&mut self, id: u64) {
        if let Some(pos) = self.notification_order.iter().position(|n| *n == id) {
            self.notification_order.remove(pos);
        }
    }

    fn total_notifications(&self) -> usize {
        self.notifications_by_pane.values().map(|v| v.len()).sum()
    }

    fn flatten_notifications(&self) -> Vec<Notification> {
        let mut notifications = Vec::with_capacity(self.notification_order.len());
        for id in self.notification_order.iter().rev() {
            let mut found = None;
            for entry in self.notifications_by_pane.values() {
                if let Some(notification) = entry.iter().find(|n| n.id == *id) {
                    found = Some(notification.clone());
                    break;
                }
            }
            if let Some(notification) = found {
                notifications.push(notification);
            }
        }
        notifications
    }

    fn move_selection_down(&mut self) {
        let count = self.total_notifications();
        if count == 0 {
            self.selected_index = 0;
            return;
        }
        self.selected_index = self.selected_index.saturating_add(1).min(count - 1);
    }

    fn move_selection_up(&mut self) {
        self.selected_index = self.selected_index.saturating_sub(1);
    }

    fn clamp_selection(&mut self) {
        let count = self.total_notifications();
        if count == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= count {
            self.selected_index = count - 1;
        }
    }

    fn focus_selected_pane(&mut self) {
        let notifications = self.flatten_notifications();
        let Some(notification) = notifications.get(self.selected_index) else {
            return;
        };
        if let Some(pane) = self.pane_info.get(&notification.pane_id) {
            if pane.is_plugin {
                focus_plugin_pane(notification.pane_id, true);
            } else {
                focus_terminal_pane(notification.pane_id, true);
            }
        } else {
            self.error = Some("pane not found".to_string());
        }
    }

    fn render_compact(&mut self, cols: usize) {
        let count = self.total_notifications();
        let text = if count == 0 {
            "Inbox: 0".to_string()
        } else {
            format!("Inbox: {}", count)
        };
        let line = trim_to_cols(&text, cols);
        print_text_with_coordinates(Text::new(line), 0, 0, None, None);
    }

    fn render_list(&mut self, rows: usize, cols: usize) {
        let header = format!("Inbox ({})", self.total_notifications());
        let header_line = trim_to_cols(&header, cols);
        print_text_with_coordinates(Text::new(header_line), 0, 0, None, None);

        if let Some(error) = self.error.as_ref() {
            let error_line = trim_to_cols(&format!("Error: {}", error), cols);
            if rows > 1 {
                print_text_with_coordinates(Text::new(error_line), 0, 1, None, None);
            }
            return;
        }

        let notifications = self.flatten_notifications();
        let mut y = 1usize;
        for (index, notification) in notifications.iter().enumerate() {
            if y >= rows {
                break;
            }
            let prefix = if index == self.selected_index {
                ">"
            } else {
                " "
            };
            let time = notification.timestamp.format("%H:%M").to_string();
            let pane_info = self.pane_info.get(&notification.pane_id);
            let session_name = pane_info
                .map(|p| p.session_name.as_str())
                .unwrap_or("unknown");
            let tab_name = pane_info.map(|p| p.tab_name.as_str()).unwrap_or("unknown");
            let pane_title = pane_info
                .map(|p| p.pane_title.as_str())
                .unwrap_or("unknown");
            let line = format!(
                "{} [{}] {} | {}/{} | {}",
                prefix, time, notification.message, session_name, tab_name, pane_title
            );
            let line = trim_to_cols(&line, cols);
            print_text_with_coordinates(Text::new(line), 0, y, None, None);
            y = y.saturating_add(1);
        }
        if notifications.is_empty() && rows > 1 {
            let empty_line = trim_to_cols("(no notifications)", cols);
            print_text_with_coordinates(Text::new(empty_line), 0, 1, None, None);
        }
    }
}

fn trim_to_cols(text: &str, cols: usize) -> String {
    if cols == 0 {
        return String::new();
    }
    text.chars().take(cols).collect()
}
