// Craft Hub – system tray (StatusNotifierItem) integration.
//
// @author    Mihai Calin Simion <simion.mihai.calin@gmail.com> | https://smcstylus.com
// @copyright Copyright (c) 2026 Mihai Calin Simion
// @license   MIT, see the LICENSE file
// @link      https://github.com/smcstylus/craft-hub

//! Linux StatusNotifierItem + DBusMenu. All bus work stays off the egui thread.
use crate::i18n::Language;
use eframe::egui;
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    Online(bool),
    Show,
    About,
    Quit,
}
enum Control {
    Language(Language),
    Stop,
}

pub(super) struct Tray {
    events: mpsc::Receiver<Event>,
    control: mpsc::Sender<Control>,
    pub available: bool,
    pub hidden: bool,
    pub quitting: bool,
}
impl Tray {
    pub fn start(
        ctx: &egui::Context,
        icon: egui::IconData,
        language: Language,
        can_hide: bool,
    ) -> Self {
        let (send, events) = mpsc::channel();
        let (control, receive) = mpsc::channel();
        let ctx = ctx.clone();
        #[cfg(target_os = "linux")]
        if can_hide {
            std::thread::spawn(move || linux::run(ctx, icon, language, send, receive));
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (ctx, icon, language, send, receive, can_hide);
        }
        Self {
            events,
            control,
            available: false,
            hidden: false,
            quitting: false,
        }
    }
    pub fn language(&self, language: Language) {
        let _ = self.control.send(Control::Language(language));
    }
    pub fn quit(&mut self) {
        self.quitting = true;
    }

    /// Returns true when the existing About dialog should be opened.
    pub fn tick(&mut self, ctx: &egui::Context, busy: bool) -> bool {
        let mut about = false;
        for event in self.events.try_iter() {
            match event {
                Event::Online(available) => {
                    self.available = available;
                    if !available && self.hidden {
                        self.hidden = false;
                        show(ctx);
                    }
                }
                Event::Show | Event::About => {
                    self.hidden = false;
                    show(ctx);
                    about |= event == Event::About;
                }
                Event::Quit => self.quitting = true,
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if self.available {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden = true;
            } else {
                self.quitting = true;
            }
        }
        if self.quitting {
            if busy {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hidden = false;
                show(ctx);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        about
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.control.send(Control::Stop);
    }
}
fn show(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    ctx.request_repaint();
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::i18n::tr;
    use ksni::blocking::TrayMethods;
    use std::time::Duration;

    struct Item {
        ctx: egui::Context,
        send: mpsc::Sender<Event>,
        language: Language,
        icon: egui::IconData,
    }
    impl Item {
        fn event(&self, event: Event) {
            let _ = self.send.send(event);
            // Restore commands are queued before waking the native event loop,
            // including recovery when the desktop panel disappears while hidden.
            if matches!(
                event,
                Event::Show | Event::About | Event::Quit | Event::Online(false)
            ) {
                show(&self.ctx);
            }
            self.ctx.request_repaint();
        }
    }
    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "local.craft.hub".into()
        }
        fn title(&self) -> String {
            "Craft Hub".into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            vec![ksni::Icon {
                width: self.icon.width as i32,
                height: self.icon.height as i32,
                data: self
                    .icon
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[3], p[0], p[1], p[2]])
                    .collect(),
            }]
        }
        fn activate(&mut self, _: i32, _: i32) {
            self.event(Event::Show);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            [
                ("Show", Event::Show),
                ("About", Event::About),
                ("Quit", Event::Quit),
            ]
            .into_iter()
            .map(|(label, event)| {
                ksni::menu::StandardItem {
                    label: tr(self.language, label).into(),
                    activate: Box::new(move |item: &mut Self| item.event(event)),
                    ..Default::default()
                }
                .into()
            })
            .collect()
        }
        fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
            self.event(Event::Online(false));
            // A disappearing panel must never strand the hidden main window.
            false
        }
    }
    pub(super) fn run(
        ctx: egui::Context,
        icon: egui::IconData,
        language: Language,
        send: mpsc::Sender<Event>,
        receive: mpsc::Receiver<Control>,
    ) {
        let item = Item {
            ctx: ctx.clone(),
            send: send.clone(),
            language,
            icon,
        };
        let handle = match item.spawn() {
            Ok(handle) => handle,
            Err(error) => {
                eprintln!("Craft Hub system tray unavailable: {error}");
                let _ = send.send(Event::Online(false));
                ctx.request_repaint();
                return;
            }
        };
        let _ = send.send(Event::Online(true));
        ctx.request_repaint();
        loop {
            match receive.recv_timeout(Duration::from_secs(1)) {
                Ok(Control::Language(language)) => {
                    handle.update(|item| item.language = language);
                }
                Ok(Control::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if handle.is_closed() {
                let _ = send.send(Event::Online(false));
                show(&ctx);
                break;
            }
        }
        handle.shutdown().wait();
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ksni::Tray as _;
        #[test]
        fn tray_menu_has_exact_actions_localized_and_argb_icon() {
            let (send, receive) = mpsc::channel();
            let mut item = Item {
                ctx: egui::Context::default(),
                send,
                language: Language::EN,
                icon: egui::IconData {
                    width: 1,
                    height: 1,
                    rgba: vec![10, 20, 30, 40],
                },
            };
            assert_eq!(item.icon_pixmap()[0].data, vec![40, 10, 20, 30]);
            for (language, expected) in [
                (Language::EN, ["Show", "About", "Quit"]),
                (Language::RO, ["Arată", "Despre", "Ieșire"]),
            ] {
                item.language = language;
                for (entry, (label, action)) in
                    item.menu().into_iter().zip(expected.into_iter().zip([
                        Event::Show,
                        Event::About,
                        Event::Quit,
                    ]))
                {
                    let ksni::MenuItem::Standard(entry) = entry else {
                        panic!("Expected action")
                    };
                    assert_eq!(entry.label, label);
                    (entry.activate)(&mut item);
                    assert_eq!(receive.try_recv().unwrap(), action);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn frame(tray: &mut Tray, close: bool, busy: bool) -> (bool, Vec<egui::ViewportCommand>) {
        let ctx = egui::Context::default();
        let mut input = egui::RawInput::default();
        if close {
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .events
                .push(egui::ViewportEvent::Close);
        }
        let mut about = false;
        let output = ctx.run(input, |ctx| about = tray.tick(ctx, busy));
        (
            about,
            output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .clone(),
        )
    }
    fn fixture() -> (Tray, mpsc::Sender<Event>) {
        let (send, events) = mpsc::channel();
        let (control, _) = mpsc::channel();
        (
            Tray {
                events,
                control,
                available: true,
                hidden: false,
                quitting: false,
            },
            send,
        )
    }
    #[test]
    fn close_hides_show_and_about_restore_and_quit_really_closes() {
        let (mut tray, send) = fixture();
        let (_, commands) = frame(&mut tray, true, false);
        assert!(tray.hidden);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose));
        assert!(commands.contains(&egui::ViewportCommand::Visible(false)));
        send.send(Event::About).unwrap();
        assert!(frame(&mut tray, false, false).0);
        assert!(!tray.hidden);
        send.send(Event::Quit).unwrap();
        assert!(
            frame(&mut tray, false, false)
                .1
                .contains(&egui::ViewportCommand::Close)
        );
    }
    #[test]
    fn missing_or_lost_tray_never_strands_the_window_and_quit_waits_for_work() {
        let (mut tray, send) = fixture();
        tray.hidden = true;
        send.send(Event::Online(false)).unwrap();
        assert!(
            frame(&mut tray, false, false)
                .1
                .contains(&egui::ViewportCommand::Visible(true))
        );
        assert!(!tray.hidden);
        let (_, commands) = frame(&mut tray, true, true);
        assert!(tray.quitting);
        assert!(commands.contains(&egui::ViewportCommand::CancelClose));
        assert!(!commands.contains(&egui::ViewportCommand::Close));
        assert!(
            frame(&mut tray, false, false)
                .1
                .contains(&egui::ViewportCommand::Close)
        );
    }
}
