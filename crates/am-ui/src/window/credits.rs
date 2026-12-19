use super::{HesperWindow, clear_box_children};
use am_lyrics::ParsedLyrics;
use gtk4::{self as gtk, glib};
use libadwaita::{self as adw, prelude::*};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct TrackCredits {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork_url: Option<String>,
    pub release_date: Option<String>,
    pub groups: Vec<TrackCreditGroup>,
}

#[derive(Debug, Clone)]
pub struct TrackCreditGroup {
    pub title: String,
    /// Name and localized list of roles in Apple Music order.
    pub members: Vec<(String, String)>,
}

#[derive(Debug)]
pub enum TrackCreditsUpdate {
    Metadata(TrackCredits),
    Lyrics(Arc<ParsedLyrics>),
}

fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .max_width_chars(28)
        .selectable(true)
        .build();
    label.add_css_class(class);
    label
}

fn release_date(date: &str) -> String {
    if am_core::active_language() == am_core::ResolvedLanguage::ZhCn
        && let [year, month, day] = date.split('-').collect::<Vec<_>>().as_slice()
        && let (Ok(m), Ok(d)) = (month.parse::<u8>(), day.parse::<u8>())
    {
        return format!("{year}年{m}月{d}日");
    }
    date.to_owned()
}

impl HesperWindow {
    fn render_credits(&self, content: &gtk::Box, credits: &TrackCredits) {
        clear_box_children(content);
        let summary = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        summary.append(&self.create_bound_thumb(
            credits.artwork_url.as_deref(),
            92,
            "hesper-credits-cover",
        ));
        let metadata = gtk::Box::new(gtk::Orientation::Vertical, 3);
        metadata.set_valign(gtk::Align::Center);
        metadata.set_hexpand(true);
        metadata.append(&label(&credits.title, "hesper-dialog-title"));
        for field in [&credits.album, &credits.artist] {
            if !field.is_empty() {
                metadata.append(&label(field, "hesper-credits-value"));
            }
        }
        if let Some(date) = &credits.release_date {
            metadata.append(&label(&release_date(date), "hesper-dialog-subtitle"));
        }
        summary.append(&metadata);
        content.append(&summary);

        for group in &credits.groups {
            let section = gtk::Box::new(gtk::Orientation::Vertical, 9);
            section.append(&label(&group.title, "hesper-credits-heading"));
            let rows = gtk::Box::new(gtk::Orientation::Vertical, 10);
            rows.add_css_class("hesper-credits-grid-card");
            for (name, roles) in &group.members {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.set_homogeneous(!roles.is_empty());
                row.append(&label(name, "hesper-credits-value"));
                if !roles.is_empty() {
                    let roles = label(roles, "hesper-dialog-subtitle");
                    roles.set_xalign(1.0);
                    roles.set_justify(gtk::Justification::Right);
                    row.append(&roles);
                }
                rows.append(&row);
            }
            section.append(&rows);
            content.append(&section);
        }
    }

    fn credits_sheet(
        &self,
        heading: &str,
        loading: bool,
        controls: Option<&gtk::Box>,
    ) -> (adw::Dialog, gtk::Box, gtk::Spinner) {
        let width = (self.width() - 48).clamp(320, 480);
        let dialog = adw::Dialog::builder()
            .title(heading)
            .presentation_mode(adw::DialogPresentationMode::Floating)
            .content_width(width)
            .follows_content_size(true)
            .build();
        dialog.add_css_class("hesper-credits-dialog");
        let root = gtk::Box::new(gtk::Orientation::Vertical, 16);
        root.set_width_request(width);
        root.add_css_class("hesper-dialog-sheet-content");

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let title = label(heading, "hesper-dialog-title");
        title.set_selectable(false);
        title.set_hexpand(true);
        header.append(&title);
        let spinner = gtk::Spinner::builder()
            .spinning(loading)
            .visible(loading)
            .build();
        header.append(&spinner);
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(am_core::tr("Close"))
            .focus_on_click(false)
            .css_classes(["flat", "circular", "hesper-dialog-close-btn"])
            .build();
        let weak = dialog.downgrade();
        close.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.close();
            }
        });
        header.append(&close);
        root.append(&header);
        if let Some(controls) = controls {
            root.append(controls);
        }

        let content = gtk::Box::new(gtk::Orientation::Vertical, 20);
        content.set_margin_end(12);
        content.set_margin_bottom(2);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height((self.height() - 168).clamp(120, 512))
            .overlay_scrolling(true)
            .child(&content)
            .build();
        root.append(&scroll);
        dialog.set_child(Some(&root));
        (dialog, content, spinner)
    }

    fn lyrics_preview(&self, lyrics: Arc<ParsedLyrics>) -> Option<gtk::Box> {
        let excerpt = lyrics
            .lines
            .iter()
            .map(|line| {
                if line.text.is_empty() {
                    line.background_text.as_deref().unwrap_or("")
                } else {
                    &line.text
                }
            })
            .filter(|text| !text.trim().is_empty())
            .take(3)
            .collect::<Vec<_>>();
        if excerpt.is_empty() {
            return None;
        }
        let section = gtk::Box::new(gtk::Orientation::Vertical, 9);
        section.append(&label(am_core::tr("Lyrics"), "hesper-credits-heading"));
        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("hesper-credits-grid-card");
        for text in excerpt {
            let preview = label(text, "hesper-credits-value");
            preview.set_wrap(false);
            preview.set_single_line_mode(true);
            preview.set_ellipsize(gtk::pango::EllipsizeMode::End);
            card.append(&preview);
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.append(&gtk::Label::new(Some(am_core::tr("View Full Lyrics"))));
        row.append(&gtk::Image::from_icon_name("go-next-symbolic"));
        let open = gtk::Button::builder()
            .css_classes(["flat", "accent"])
            .halign(gtk::Align::Start)
            .child(&row)
            .build();
        let window = self.downgrade();
        open.connect_clicked(move |_| {
            if let Some(win) = window.upgrade() {
                win.present_static_lyrics(&lyrics);
            }
        });
        card.append(&open);
        section.append(&card);
        Some(section)
    }

    fn present_static_lyrics(&self, lyrics: &ParsedLyrics) {
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 16);
        let translation = gtk::CheckButton::with_label(am_core::tr("Show Translations"));
        let romanization = gtk::CheckButton::with_label(am_core::tr("Show Transliteration"));
        if lyrics
            .lines
            .iter()
            .any(|line| !line.translations.is_empty())
        {
            controls.append(&translation);
        }
        if lyrics
            .lines
            .iter()
            .any(|line| !line.transliterations.is_empty())
        {
            controls.append(&romanization);
        }
        let (dialog, content, _) = self.credits_sheet(
            am_core::tr("Lyrics"),
            false,
            controls.first_child().is_some().then_some(&controls),
        );
        content.set_spacing(8);
        for line in &lyrics.lines {
            let verse = gtk::Box::new(gtk::Orientation::Vertical, 2);
            if !line.text.is_empty() || line.background_text.is_none() {
                verse.append(&label(&line.text, "hesper-credits-value"));
            }
            if let Some(bg) = &line.background_text {
                verse.append(&label(bg, "hesper-dialog-subtitle"));
            }
            for (toggle, entries) in [
                (&translation, &line.translations),
                (&romanization, &line.transliterations),
            ] {
                for (_, text) in entries {
                    let sub = label(text, "hesper-dialog-subtitle");
                    toggle
                        .bind_property("active", &sub, "visible")
                        .sync_create()
                        .build();
                    verse.append(&sub);
                }
            }
            content.append(&verse);
        }
        dialog.present(Some(self));
    }

    pub fn present_track_credits_dialog(
        &self,
        basic: TrackCredits,
        pending: Option<async_channel::Receiver<TrackCreditsUpdate>>,
    ) {
        let (dialog, content, spinner) =
            self.credits_sheet(am_core::tr("Credits"), pending.is_some(), None);
        self.render_credits(&content, &basic);
        dialog.present(Some(self));

        if let Some(rx) = pending {
            let window = self.downgrade();
            let content = content.downgrade();
            let spinner = spinner.downgrade();
            let cancel = rx.clone();
            dialog.connect_closed(move |_| {
                cancel.close();
            });
            glib::spawn_future_local(async move {
                let mut preview = None;
                while let Ok(update) = rx.recv().await {
                    let (Some(win), Some(content)) = (window.upgrade(), content.upgrade()) else {
                        break;
                    };
                    match update {
                        TrackCreditsUpdate::Metadata(credits) => {
                            win.render_credits(&content, &credits)
                        }
                        TrackCreditsUpdate::Lyrics(lyrics) => preview = win.lyrics_preview(lyrics),
                    }
                    if let Some(section) = &preview {
                        content.insert_child_after(section, content.first_child().as_ref());
                    }
                }
                if let Some(spinner) = spinner.upgrade() {
                    spinner.stop();
                    spinner.set_visible(false);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn lyrics_preview_survives_late_metadata_and_opens_scrollable_lyrics_with_optional_languages() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperCreditLyricsTest")
                .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gtk::gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            win.present();
            win.allocate(500, 740, -1, None);
            assert!(win.lyrics_preview(Arc::default()).is_none());
            let (tx, rx) = async_channel::bounded(2);
            let credits = TrackCredits {
                title: "Test".into(),
                groups: vec![TrackCreditGroup {
                    title: "Group".into(),
                    members: vec![],
                }],
                ..Default::default()
            };
            win.present_track_credits_dialog(TrackCredits::default(), Some(rx));
            let dialog = win.visible_dialog().unwrap();
            let xml = format!(
                r#"<tt><body><div>
                <p>A &amp; B<span role="x-translation">译文</span><span role="x-roman">ABC</span></p>
                <p/><p>Two</p><p>Three</p>{}</div></body></tt>"#,
                "<p>More</p>".repeat(40)
            );
            let lyrics = Arc::new(am_lyrics::parse_ttml(&xml).unwrap());
            tx.try_send(TrackCreditsUpdate::Lyrics(lyrics)).unwrap();
            tx.try_send(TrackCreditsUpdate::Metadata(credits)).unwrap();
            drop(tx);
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            let scroll_content = |dialog: &adw::Dialog| {
                let scroll = dialog
                    .child()
                    .unwrap()
                    .last_child()
                    .and_downcast::<gtk::ScrolledWindow>()
                    .unwrap();
                let content = scroll
                    .child()
                    .and_downcast::<gtk::Viewport>()
                    .unwrap()
                    .child()
                    .unwrap();
                (scroll, content)
            };
            let (_, content) = scroll_content(&dialog);
            assert_eq!(content.observe_children().n_items(), 3);
            let section = content.first_child().unwrap().next_sibling().unwrap();
            let card = section.last_child().unwrap();
            let mut child = card.first_child().unwrap();
            for text in ["A & B", "Two", "Three"] {
                assert_eq!(child.downcast_ref::<gtk::Label>().unwrap().label(), text);
                child = child.next_sibling().unwrap();
            }
            child.downcast::<gtk::Button>().unwrap().emit_clicked();
            let full = win.visible_dialog().unwrap();
            assert_ne!(full, dialog);
            let (scroll, content) = scroll_content(&full);
            assert!(
                content.measure(gtk::Orientation::Vertical, 380).1 > scroll.max_content_height()
            );
            assert_eq!(content.observe_children().n_items(), 44);
            let controls = scroll.prev_sibling().unwrap();
            let translation = controls
                .first_child()
                .and_downcast::<gtk::CheckButton>()
                .unwrap();
            let romanization = controls
                .last_child()
                .and_downcast::<gtk::CheckButton>()
                .unwrap();
            let first = content.first_child().unwrap();
            let translated = first.first_child().unwrap().next_sibling().unwrap();
            let romanized = translated.next_sibling().unwrap();
            assert!(!translated.get_visible() && !romanized.get_visible());
            translation.set_active(true);
            assert!(translated.get_visible() && !romanized.get_visible());
            romanization.set_active(true);
            translation.set_active(false);
            assert!(!translated.get_visible() && romanized.get_visible());
            full.force_close();
            dialog.force_close();
            win.close();
        });
    }

    #[test]
    fn credits_replace_the_basic_summary_in_the_same_scrollable_dialog() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperCreditsTest")
                .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gtk::gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(am_core::AtomicClockStore::new()));
            win.present();
            win.allocate(500, 740, -1, None);
            let mut credits = TrackCredits {
                title: "八音盒".into(),
                album: "Hello Future - The 1st Album Repackage - EP".into(),
                artist: "NCT DREAM".into(),
                ..Default::default()
            };
            let (tx, rx) = async_channel::bounded(1);
            win.present_track_credits_dialog(credits.clone(), Some(rx));
            let dialog = win.visible_dialog().unwrap();
            assert_eq!(
                dialog.presentation_mode(),
                adw::DialogPresentationMode::Floating
            );
            let root = dialog.child().unwrap();
            let scroll = root
                .last_child()
                .and_downcast::<gtk::ScrolledWindow>()
                .unwrap();
            let content = scroll
                .child()
                .and_downcast::<gtk::Viewport>()
                .unwrap()
                .child()
                .unwrap();
            let summary = content.first_child().unwrap();
            assert!(summary.next_sibling().is_none());
            assert!(
                summary
                    .first_child()
                    .unwrap()
                    .is::<crate::HesperArtworkFrame>()
            );
            credits.release_date = Some("2021-06-28".into());
            for (title, role, count) in [
                ("出演艺人", "声乐", 7),
                ("作曲和作词", "作曲家、编曲", 3),
                ("制作和工程", "录音工程师、混音工程师", 4),
            ] {
                credits.groups.push(TrackCreditGroup {
                    title: title.into(),
                    members: vec![("Artist A & B".to_owned(), role.to_owned()); count],
                });
            }
            tx.try_send(TrackCreditsUpdate::Metadata(credits)).unwrap();
            let ctx = glib::MainContext::default();
            while ctx.pending() {
                ctx.iteration(false);
            }
            assert_eq!(win.visible_dialog().as_ref(), Some(&dialog));
            assert_eq!(content.observe_children().n_items(), 4);
            assert!(root.measure(gtk::Orientation::Horizontal, -1).0 <= 452);
            assert!(
                content.measure(gtk::Orientation::Vertical, 380).1 > scroll.max_content_height()
            );
            let metadata = content.first_child().unwrap().last_child().unwrap();
            let date = metadata.last_child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(date.label(), release_date("2021-06-28"));
            let group = content.last_child().unwrap();
            let heading = group.first_child().and_downcast::<gtk::Label>().unwrap();
            assert_eq!(heading.label(), "制作和工程");
            let role = group
                .last_child()
                .unwrap()
                .last_child()
                .unwrap()
                .last_child()
                .and_downcast::<gtk::Label>()
                .unwrap();
            assert_eq!(role.label(), "录音工程师、混音工程师");
            dialog.force_close();
            win.close();
        });
    }
}
