use super::*;

const PREFETCH_DISTANCE_PX: f64 = 500.0;

pub(super) struct LibraryPagination {
    scroller: gtk::ScrolledWindow,
    spinner: gtk::Spinner,
    retry: gtk::Button,
    has_more: Cell<bool>,
    failed: Cell<bool>,
    loading: Cell<bool>,
    check_queued: Cell<bool>,
}

impl HesperWindow {
    pub(super) fn wire_library_pagination(&self) {
        let pages = LibraryTab::ALL.map(|tab| {
            let (_, _, container) = self.library_tab_widgets(tab);
            let list = match container {
                LibraryContainer::List(list) => list.upcast_ref::<gtk::Widget>(),
                LibraryContainer::Grid(grid) => grid.upcast_ref::<gtk::Widget>(),
            };
            let pane = list
                .parent()
                .and_downcast::<gtk::Box>()
                .expect("library list pane");
            let scroller = pane
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
                .expect("library list scroller");
            let spinner = gtk::Spinner::builder()
                .halign(gtk::Align::Center)
                .width_request(14)
                .height_request(14)
                .css_classes(["dim-label"])
                .visible(false)
                .build();
            let retry = gtk::Button::builder()
                .halign(gtk::Align::Center)
                .label(am_core::tr("Retry Loading"))
                .css_classes(["flat", "pill"])
                .visible(false)
                .build();
            pane.append(&spinner);
            pane.append(&retry);

            let weak = self.downgrade();
            scroller.vadjustment().connect_changed(move |_| {
                if let Some(window) = weak.upgrade() {
                    if tab == LibraryTab::Songs {
                        window.maybe_append_library_songs_rows();
                    }
                    window.schedule_library_pagination(tab);
                }
            });
            let weak = self.downgrade();
            scroller.vadjustment().connect_value_changed(move |_| {
                if let Some(window) = weak.upgrade() {
                    if tab == LibraryTab::Songs {
                        window.maybe_append_library_songs_rows();
                    }
                    window.schedule_library_pagination(tab);
                }
            });
            let weak = self.downgrade();
            scroller.connect_map(move |_| {
                if let Some(window) = weak.upgrade() {
                    if tab == LibraryTab::Songs {
                        window.maybe_append_library_songs_rows();
                    }
                    window.schedule_library_pagination(tab);
                }
            });
            let weak = self.downgrade();
            retry.connect_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.load_next_library_page(tab, true);
                }
            });
            LibraryPagination {
                scroller,
                spinner,
                retry,
                has_more: Cell::default(),
                failed: Cell::default(),
                loading: Cell::default(),
                check_queued: Cell::default(),
            }
        });
        assert!(self.imp().library_pagination.set(pages).is_ok());
    }

    pub(super) fn sync_library_pagination(&self, vm: &LibraryViewModel) {
        let page = self.library_pagination(vm.tab);
        page.has_more.set(vm.signed_in && vm.has_more);
        page.failed.set(vm.signed_in && vm.page_failed);
        page.set_loading(false);
        self.schedule_library_pagination(vm.tab);
    }

    pub(super) fn reset_library_pagination(&self) {
        for page in self
            .imp()
            .library_pagination
            .get()
            .expect("library pagination")
        {
            page.has_more.set(false);
            page.failed.set(false);
            page.set_loading(false);
        }
    }

    fn library_pagination(&self, tab: LibraryTab) -> &LibraryPagination {
        &self
            .imp()
            .library_pagination
            .get()
            .expect("library pagination")[tab.index()]
    }

    fn schedule_library_pagination(&self, tab: LibraryTab) {
        let Some(pages) = self.imp().library_pagination.get() else {
            return;
        };
        let page = &pages[tab.index()];
        if !page.has_more.get()
            || page.failed.get()
            || page.loading.get()
            || page.check_queued.replace(true)
        {
            return;
        }
        let weak = self.downgrade();
        glib::idle_add_local_once(move || {
            if let Some(window) = weak.upgrade() {
                window.library_pagination(tab).check_queued.set(false);
                window.load_next_library_page(tab, false);
            }
        });
    }

    fn load_next_library_page(&self, tab: LibraryTab, retry: bool) {
        let imp = self.imp();
        let page = self.library_pagination(tab);
        if !imp.signed_in.get()
            || imp.active_library_tab.get() != tab
            || !page.scroller.is_mapped()
            || page.loading.get()
        {
            return;
        }
        if tab == LibraryTab::Songs && self.has_pending_library_songs_rows() {
            if self.maybe_append_library_songs_rows() > 0 {
                return;
            }
            return;
        }
        let ready = if retry {
            page.failed.get()
        } else {
            let scroll = page.scroller.vadjustment();
            page.has_more.get()
                && !page.failed.get()
                && scroll.page_size() > 0.0
                && scroll.upper() - scroll.page_size() - scroll.value() <= PREFETCH_DISTANCE_PX
        };
        if ready {
            page.set_loading(true);
            self.emit_action(UiAction::LoadLibraryMore { tab });
        }
    }
}

impl LibraryPagination {
    fn set_loading(&self, loading: bool) {
        self.loading.set(loading);
        self.spinner.set_visible(loading);
        self.spinner.set_spinning(loading);
        self.retry.set_visible(!loading && self.failed.get());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use am_core::AtomicClockStore;

    #[test]
    fn near_end_loads_once_and_failed_page_waits_for_retry() {
        crate::run_gtk_test(|| {
            crate::load_base_stylesheet();
            let app = adw::Application::builder()
                .application_id("io.github.scsfu.HesperPaginationTest")
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(None::<&gio::Cancellable>).unwrap();
            let win = HesperWindow::new(&app, Arc::new(AtomicClockStore::new()));
            let tab = LibraryTab::Songs;
            win.restore_startup_page(tab.sidebar_page());
            let actions = win.action_receiver();
            while actions.try_recv().is_ok() {}
            let mut vm = LibraryViewModel {
                tab,
                signed_in: true,
                has_more: true,
                ..Default::default()
            };
            win.set_library(&vm);
            win.present();
            let page = win.library_pagination(tab);
            assert!(page.scroller.is_mapped());
            let adjustment = page.scroller.vadjustment();

            adjustment.configure(0.0, 0.0, 3000.0, 1.0, 100.0, 600.0);
            win.load_next_library_page(tab, false);
            assert!(actions.try_recv().is_err());

            adjustment.set_value(2000.0);
            win.load_next_library_page(tab, false);
            win.load_next_library_page(tab, false);
            assert_eq!(actions.try_recv(), Ok(UiAction::LoadLibraryMore { tab }));
            assert!(actions.try_recv().is_err());
            assert!(page.spinner.is_spinning());

            vm.page_failed = true;
            win.set_library(&vm);
            win.load_next_library_page(tab, false);
            assert!(actions.try_recv().is_err());
            assert!(page.retry.get_visible());
            assert!(!page.spinner.is_spinning());
            page.retry.emit_clicked();
            assert_eq!(actions.try_recv(), Ok(UiAction::LoadLibraryMore { tab }));

            vm.page_failed = false;
            win.set_library(&vm);
            adjustment.configure(0.0, 0.0, 600.0, 1.0, 100.0, 600.0);
            win.load_next_library_page(tab, false);
            assert_eq!(actions.try_recv(), Ok(UiAction::LoadLibraryMore { tab }));
            vm.has_more = false;
            win.set_library(&vm);
            assert!(!page.spinner.is_spinning());
            assert!(!page.retry.get_visible());
            win.close();
        });
    }
}
