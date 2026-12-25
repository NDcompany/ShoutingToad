//! "Picture description writer" window (see [`crate::alttext`]).

use super::{cell, centered, App, ISSUE, WARNING};
use crate::ai::Provider;
use crate::alttext::{self, AltSuggestion};
use eframe::egui::{self, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

pub(super) struct AltState {
    pub show: bool,
    /// Pictures that need a text, counted when the window opens.
    found: usize,
    max: usize,
    rows: Vec<AltSuggestion>,
    rx: Option<Receiver<AltSuggestion>>,
    cancel: Arc<AtomicBool>,
    total: usize,
}

impl Default for AltState {
    fn default() -> Self {
        AltState {
            show: false,
            found: 0,
            max: 50,
            rows: Vec::new(),
            rx: None,
            cancel: Arc::new(AtomicBool::new(false)),
            total: 0,
        }
    }
}

impl App {
    fn start_alt(&mut self) {
        let mut todo = alttext::candidates(&self.crawl);
        todo.truncate(self.alt.max);
        let cfg = self.settings.ai.clone();
        let (tx, rx) = channel();
        self.alt.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.alt.cancel.clone();
        self.alt.rows.clear();
        self.alt.total = todo.len();
        std::thread::spawn(move || {
            let mut failed = 0;
            for mut s in todo {
                if cancel.load(Ordering::Relaxed) || failed == 5 {
                    break;
                }
                alttext::describe(&cfg, &mut s);
                failed = if s.error.is_some() { failed + 1 } else { 0 };
                if tx.send(s).is_err() {
                    break;
                }
            }
        });
        self.alt.rx = Some(rx);
    }

    pub(super) fn open_alt(&mut self) {
        self.alt.found = alttext::candidates(&self.crawl).len();
        self.alt.show = true;
    }

    /// Forget suggestions that belong to another crawl.
    pub(super) fn reset_alt(&mut self) {
        self.alt.cancel.store(true, Ordering::Relaxed);
        self.alt.rx = None;
        self.alt.rows.clear();
        self.alt.show = false;
    }

    pub(super) fn alt_dialog(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.alt.rx {
            loop {
                match rx.try_recv() {
                    Ok(s) => self.alt.rows.push(s),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                        break;
                    }
                    Err(_) => {
                        self.alt.rx = None;
                        break;
                    }
                }
            }
        }
        if !self.alt.show {
            return;
        }
        let (mut open, mut start, mut export) = (true, false, false);
        egui::Window::new("Picture description writer")
            .open(&mut open)
            .default_size([1040.0, 560.0])
            .default_pos(centered(ctx, [1040.0, 560.0]))
            .max_size(ctx.screen_rect().size() - egui::vec2(40.0, 80.0))
            .show(ctx, |ui| {
                let n = self.alt.found;
                let ai = &self.settings.ai;
                let ready = ai.provider != Provider::Offline && ai.ready();
                ui.horizontal(|ui| {
                    ui.label(format!("{n} pictures have no usable alt text."));
                    ui.label(
                        RichText::new(if ready {
                            format!("Asks {} ({})", ai.provider.label(), ai.model)
                        } else {
                            "Needs an AI service, or a model on your computer".into()
                        })
                        .weak(),
                    );
                    if ui.link("Change…").clicked() {
                        self.show_ai_settings = true;
                    }
                });
                ui.label(
                    RichText::new("Each picture is sent to the service above, and a paid one charges you for it. Read every suggestion before you use it.")
                        .small()
                        .color(WARNING),
                );
                ui.horizontal(|ui| {
                    let running = self.alt.rx.is_some();
                    if ui
                        .add_enabled(
                            ready && !running && n > 0,
                            egui::Button::new(RichText::new("Write descriptions").strong()),
                        )
                        .clicked()
                    {
                        start = true;
                    }
                    ui.label("Pictures, the ones on most pages first");
                    ui.add(egui::DragValue::new(&mut self.alt.max).range(1..=5000));
                    if running {
                        if ui.button("Cancel").clicked() {
                            self.alt.cancel.store(true, Ordering::Relaxed);
                        }
                        ui.label(format!("{} / {}", self.alt.rows.len(), self.alt.total));
                    }
                    if ui
                        .add_enabled(
                            !self.alt.rows.is_empty(),
                            egui::Button::new("Export CSV…"),
                        )
                        .clicked()
                    {
                        export = true;
                    }
                });
                ui.separator();
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("alts")
                            .striped(true)
                            .num_columns(4)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                for t in ["Picture", "Pages", "Suggested alt text", ""] {
                                    ui.label(RichText::new(t).strong());
                                }
                                ui.end_row();
                                for s in &self.alt.rows {
                                    cell(ui, &s.image, 70)
                                        .on_hover_text(format!("{}\nOn {}", s.reason, s.page));
                                    ui.label(s.pages.to_string());
                                    match &s.error {
                                        Some(e) => ui.label(RichText::new(e).color(ISSUE)),
                                        None if s.alt.is_empty() => ui.label(
                                            RichText::new("Looks decorative: use alt=\"\"").weak(),
                                        ),
                                        None => {
                                            ui.scope(|ui| {
                                                ui.set_max_width(480.0);
                                                ui.add(egui::Label::new(&s.alt).wrap())
                                            })
                                            .inner
                                        }
                                    };
                                    if !s.alt.is_empty() && ui.small_button("Copy").clicked() {
                                        ui.ctx().copy_text(s.alt.clone());
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            });
        self.alt.show = open;
        if start {
            self.start_alt();
        }
        if export {
            self.save_file("alt_text_suggestions.csv", "csv", |a| {
                crate::report::alt_text_csv(&a.alt.rows)
            });
        }
    }
}
