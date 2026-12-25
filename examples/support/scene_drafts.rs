//! Only the unbound document editor and explicit scene-file operations live here.
//! No capture runtime, source registries, device enumeration, replay, or hotkeys.
#[path = "scene_layers.rs"]
mod scene_layers;
use eframe::egui;
use replay_clip_core::{
    scene_plan::{MAX_SCENES, SceneBook, SceneError},
    scene_storage::{
        self, UnboundSetup,
        editor::{EditError, EditId, SceneEditor},
    },
};
use std::{io, path::Path};

#[derive(Clone, Copy)]
enum Form {
    New,
    Rename(EditId),
    Copy(EditId),
    Remove(EditId),
}
#[derive(Default)]
struct Notice {
    text: String,
    error: bool,
}
impl Notice {
    fn good(&mut self, s: impl Into<String>) {
        *self = Self {
            text: s.into(),
            error: false,
        }
    }
    fn bad(&mut self, s: impl Into<String>) {
        *self = Self {
            text: s.into(),
            error: true,
        }
    }
}
struct Incoming {
    doc: SceneEditor,
    name: String,
}
pub(crate) struct Drafts {
    doc: SceneEditor,
    layers: scene_layers::Workbench,
    file_name: Option<String>,
    dirty: bool,
    form: Option<Form>,
    name: String,
    focus_name: bool,
    incoming: Option<Incoming>,
    notice: Notice,
}
impl Default for Drafts {
    fn default() -> Self {
        let doc = SceneEditor::open(UnboundSetup::from_book(&SceneBook::default()))
            .expect("an empty draft allocates no identities");
        Self {
            doc,
            layers: Default::default(),
            file_name: None,
            dirty: false,
            form: None,
            name: String::new(),
            focus_name: false,
            incoming: None,
            notice: Notice::default(),
        }
    }
}
fn edit_message(e: EditError) -> String {
    match e {
        EditError::WouldRemoveLastScene => "Keep at least one scene in this setup.".into(),
        EditError::Draft(SceneError::DuplicateName) => "That scene name is already in use.".into(),
        EditError::Draft(SceneError::InvalidName) => {
            "Use 1–64 characters, with no surrounding spaces or control characters.".into()
        }
        EditError::Draft(SceneError::SceneLimit) => {
            format!("A setup supports up to {MAX_SCENES} scenes.")
        }
        EditError::Draft(SceneError::LayerLimit) => {
            "This scene already has the maximum number of layers.".into()
        }
        EditError::Draft(SceneError::Locked) => {
            "Unlock the layer before moving, removing, or changing its placement.".into()
        }
        EditError::Draft(SceneError::InvalidPlacement) => {
            "Use a positive rectangle that fits within 100%.".into()
        }
        EditError::Draft(SceneError::IdExhausted) => {
            "No fresh slots remain in this document session. Save As and reopen your draft.".into()
        }
        _ => "The draft changed. Select the scene again.".into(),
    }
}
fn display_name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
impl Drafts {
    pub(crate) fn has_changes(&self) -> bool {
        self.dirty
            || match self.form {
                Some(Form::New | Form::Copy(_)) => !self.name.is_empty(),
                Some(Form::Rename(id)) => self
                    .doc
                    .scenes()
                    .find(|(i, _)| *i == id)
                    .is_some_and(|(_, s)| s.name() != self.name),
                _ => false,
            }
    }
    fn current(&self) -> Option<(EditId, usize, &str)> {
        let selected = self.doc.selected()?;
        self.doc
            .scenes()
            .enumerate()
            .find_map(|(index, (id, s))| (id == selected).then_some((id, index, s.name())))
    }
    fn begin(&mut self, form: Form) {
        let old = self.current().map_or("", |(_, _, name)| name);
        self.name = match form {
            Form::New => String::new(),
            Form::Rename(_) => old.into(),
            Form::Copy(_) => format!("{} copy", old.chars().take(59).collect::<String>()),
            Form::Remove(_) => old.into(),
        };
        self.form = Some(form);
        self.focus_name = !matches!(form, Form::Remove(_));
        self.notice = Notice::default();
    }
    fn apply(&mut self) {
        let Some(form) = self.form else { return };
        let result = match form {
            Form::New => self.doc.create(&self.name).map(|_| ()),
            Form::Rename(id) => self.doc.rename(id, &self.name),
            Form::Copy(id) => self.doc.duplicate(id, &self.name).map(|_| ()),
            Form::Remove(id) => self.doc.remove(id),
        };
        match result {
            Ok(()) => {
                self.form = None;
                self.name.clear();
                self.dirty = true;
                self.notice.good("Updated this draft only.");
            }
            Err(e) => self.notice.bad(edit_message(e)),
        }
    }
    fn move_by(&mut self, delta: isize) {
        let Some((id, i, _)) = self.current() else {
            return;
        };
        let Some(to) = i
            .checked_add_signed(delta)
            .filter(|to| *to < self.doc.scenes().len())
        else {
            return;
        };
        match self.doc.move_to(id, to) {
            Ok(()) => {
                self.dirty = true;
                self.notice.good("Scene order updated.");
            }
            Err(e) => self.notice.bad(edit_message(e)),
        }
    }
    fn accept(&mut self, incoming: Incoming) {
        self.doc = incoming.doc;
        self.layers = Default::default();
        self.file_name = Some(incoming.name);
        self.incoming = None;
        self.form = None;
        self.name.clear();
        self.dirty = false;
        self.notice
            .good("Opened as a draft. No source was connected.");
    }
    fn open_file(&mut self, path: &Path) -> io::Result<()> {
        checked_file(path)?;
        let setup = scene_storage::read(path)?;
        let incoming = Incoming {
            name: display_name(path),
            doc: SceneEditor::open(setup).map_err(|e| io::Error::other(edit_message(e)))?,
        };
        if self.has_changes() {
            self.incoming = Some(incoming);
        } else {
            self.accept(incoming);
        }
        Ok(())
    }
    fn save_as(&mut self, path: &Path) -> io::Result<()> {
        checked_file(path)?;
        if self.form.is_some() || self.incoming.is_some() {
            return Err(io::Error::other("Finish or cancel the current edit first."));
        }
        scene_storage::save_new(path, &self.doc.setup())?;
        self.file_name = Some(display_name(path));
        self.dirty = false;
        self.notice
            .good("Saved a new setup file. No sources or permissions were saved.");
        Ok(())
    }
    fn file_action(&mut self, save: bool, owner: Option<usize>) {
        let result = choose_file(save, owner).and_then(|p| match p {
            Some(p) if save => self.save_as(&p),
            Some(p) => self.open_file(&p),
            None => Ok(()),
        });
        if let Err(e) = result {
            if save && e.kind() == io::ErrorKind::AlreadyExists {
                self.notice
                    .bad("That setup file already exists. Use Save As with a new name.");
            } else {
                self.notice.bad(format!(
                    "Could not {} setup: {e}",
                    if save { "save" } else { "open" }
                ));
            }
        }
    }
    pub(crate) fn show(&mut self, ui: &mut egui::Ui, owner: Option<usize>, files_available: bool) {
        ui.heading("Scene setups");
        ui.label("Offline drafts only. Selecting a scene does not change capture. Live switching and composed preview are not available.");
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.strong(self.file_name.as_deref().unwrap_or("Untitled setup"));
            if self.dirty {
                ui.label("Unsaved changes");
            }
            let ready = files_available && self.form.is_none() && self.incoming.is_none();
            if ui
                .add_enabled(ready, egui::Button::new("Open setup…"))
                .clicked()
            {
                self.file_action(false, owner);
            }
            if ui
                .add_enabled(
                    ready && self.doc.scenes().len() > 0,
                    egui::Button::new("Save As…"),
                )
                .on_hover_text("Create a new .scene file; existing files are never replaced.")
                .clicked()
            {
                self.file_action(true, owner);
            }
        });
        if !files_available {
            ui.weak("Stop the prepared or active session before opening a file dialog. Draft editing does not affect it.");
        }
        if let Some(p) = &self.incoming {
            ui.separator();
            ui.strong(format!("Replace unsaved draft with {}?", p.name));
            ui.label("Opening replaces only the draft in memory. The previous file is unchanged.");
            let mut replace = false;
            let mut keep = false;
            ui.horizontal_wrapped(|ui| {
                keep = ui.button("Keep current draft").clicked();
                replace = ui.button("Replace draft").clicked();
            });
            if keep {
                self.incoming = None;
            } else if replace {
                let p = self.incoming.take().unwrap();
                self.accept(p);
            }
            return;
        }
        ui.separator();
        let len = self.doc.scenes().len();
        ui.horizontal_wrapped(|ui| {
            ui.strong(format!("Scenes  {len}/{MAX_SCENES}"));
            if ui
                .add_enabled(
                    self.form.is_none() && len < MAX_SCENES,
                    egui::Button::new("New scene"),
                )
                .clicked()
            {
                self.begin(Form::New);
            }
        });
        if len == 0 {
            ui.label("Create your first scene to start a setup.");
        }
        let mut pick = None;
        ui.add_enabled_ui(self.form.is_none(), |ui| {
            for (n, (id, s)) in self.doc.scenes().enumerate() {
                if ui
                    .selectable_label(
                        self.doc.selected() == Some(id),
                        format!("{:02}   {}", n + 1, s.name()),
                    )
                    .clicked()
                {
                    pick = Some(id);
                }
            }
        });
        if let Some(id) = pick {
            if let Err(e) = self.doc.select(id) {
                self.notice.bad(edit_message(e));
            }
        }
        if let Some((id, index, _)) = self.current() {
            ui.add_enabled_ui(self.form.is_none(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Rename").clicked() {
                        self.begin(Form::Rename(id));
                    }
                    if ui
                        .add_enabled(len < MAX_SCENES, egui::Button::new("Duplicate"))
                        .clicked()
                    {
                        self.begin(Form::Copy(id));
                    }
                    if ui
                        .add_enabled(index > 0, egui::Button::new("Move up"))
                        .clicked()
                    {
                        self.move_by(-1);
                    }
                    if ui
                        .add_enabled(index + 1 < len, egui::Button::new("Move down"))
                        .clicked()
                    {
                        self.move_by(1);
                    }
                    if ui
                        .add_enabled(len > 1, egui::Button::new("Remove"))
                        .on_disabled_hover_text("Keep at least one scene.")
                        .clicked()
                    {
                        self.begin(Form::Remove(id));
                    }
                })
            });
        }
        if let Some(form) = self.form {
            ui.group(|ui| {
                let mut submit = false;
                if matches!(form, Form::Remove(_)) {
                    ui.strong(format!("Remove “{}” from this draft?", self.name));
                    ui.label("Nothing is deleted from disk.");
                } else {
                    let label = ui.label(match form {
                        Form::New => "New scene name",
                        Form::Rename(_) => "Rename scene",
                        _ => "Name for the copy",
                    });
                    let field = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.name)
                                .id_salt("draft-scene-name")
                                .desired_width(300.)
                                .char_limit(64),
                        )
                        .labelled_by(label.id);
                    if std::mem::take(&mut self.focus_name) {
                        field.request_focus();
                    }
                    submit = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Cancel").clicked() {
                        self.form = None;
                        self.name.clear();
                        self.notice = Notice::default();
                    }
                    let label = match form {
                        Form::New => "Create scene",
                        Form::Rename(_) => "Apply name",
                        Form::Copy(_) => "Create copy",
                        Form::Remove(_) => "Confirm remove",
                    };
                    if ui
                        .add_enabled(!self.name.trim().is_empty(), egui::Button::new(label))
                        .clicked()
                    {
                        submit = true;
                    }
                });
                if submit {
                    self.apply();
                }
            });
        }
        if self.form.is_none() {
            if let Some(outcome) = self.layers.show(ui, &mut self.doc) {
                match outcome {
                    Ok(()) => {
                        self.dirty = true;
                        self.notice.good("Updated this offline setup only.");
                    }
                    Err(e) => self.notice.bad(edit_message(e)),
                }
            }
        }
        if !self.notice.text.is_empty() {
            if self.notice.error {
                ui.colored_label(ui.visuals().error_fg_color, &self.notice.text);
            } else {
                ui.weak(&self.notice.text);
            }
        }
    }
}

// User-selected local disk path only. File data is parsed strictly by scene_storage.
// Block device namespaces, UNC, alternate streams and dot traversal.
fn checked_file(p: &Path) -> io::Result<()> {
    use std::path::{Component, Prefix};
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a local, absolute .scene path on a drive.",
        )
    };
    let mut c = p.components();
    if !matches!(c.next(),Some(Component::Prefix(x)) if matches!(x.kind(),Prefix::Disk(_)))
        || !matches!(c.next(), Some(Component::RootDir))
        || !c.all(|part| matches!(part,Component::Normal(n) if !n.to_string_lossy().contains(':')))
        || !p
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("scene"))
    {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let disk = match p.components().next() {
            Some(Component::Prefix(x)) => match x.kind() {
                Prefix::Disk(x) => x,
                _ => return Err(invalid()),
            },
            _ => return Err(invalid()),
        };
        let root = [u16::from(disk), 58, 92, 0];
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 6) {
            return Err(invalid());
        }
        let mut path = std::path::PathBuf::new();
        for part in p.components() {
            path.push(part.as_os_str());
            if let Component::Normal(n) = part {
                let upper = n.to_string_lossy().to_uppercase();
                let head = upper.split('.').next().unwrap_or("").trim_end();
                if matches!(head, "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$")
                    || (head.len() > 3
                        && (head.starts_with("COM") || head.starts_with("LPT"))
                        && head.chars().nth(3).is_some_and(|c| c.is_numeric())
                        && head.chars().count() == 4)
                {
                    return Err(invalid());
                }
                match std::fs::symlink_metadata(&path) {
                    Ok(meta) if meta.file_attributes() & 0x400 != 0 => {
                        return Err(io::Error::other(
                            "Linked or cloud-only locations are not supported for offline scene files.",
                        ));
                    }
                    Ok(_) => (),
                    Err(e) if path == p && e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}
#[cfg(windows)]
fn choose_file(save: bool, owner: Option<usize>) -> io::Result<Option<std::path::PathBuf>> {
    use std::{
        ffi::{OsString, c_void},
        os::windows::ffi::OsStringExt,
        path::PathBuf,
        ptr::{null, null_mut},
    };
    // OPENFILENAMEW, without hooks, shell commands, templates, or persistence.
    #[repr(C)]
    struct Ofn {
        size: u32,
        owner: *mut c_void,
        instance: *mut c_void,
        filter: *const u16,
        custom: *mut u16,
        custom_max: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        dir: *const u16,
        title: *const u16,
        flags: u32,
        offset: u16,
        ext_offset: u16,
        def_ext: *const u16,
        data: isize,
        hook: *mut c_void,
        template: *const u16,
        reserved: *mut c_void,
        reserved_dword: u32,
        flags_ex: u32,
    }
    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(p: *mut Ofn) -> i32;
        fn GetSaveFileNameW(p: *mut Ofn) -> i32;
        fn CommDlgExtendedError() -> u32;
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<Ofn>() == 152);
    #[cfg(target_pointer_width = "32")]
    const _: () = assert!(std::mem::size_of::<Ofn>() == 88);
    let filter: Vec<u16> = "Replay scene setups (*.scene)\0*.scene\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = (if save {
        "Save new scene setup"
    } else {
        "Open offline scene setup"
    })
    .encode_utf16()
    .chain([0])
    .collect();
    let ext: Vec<u16> = "scene".encode_utf16().chain([0]).collect();
    let mut buf = vec![0u16; 32768];
    let mut ofn = Ofn {
        size: std::mem::size_of::<Ofn>() as u32,
        owner: owner.unwrap_or(0) as *mut c_void,
        instance: null_mut(),
        filter: filter.as_ptr(),
        custom: null_mut(),
        custom_max: 0,
        filter_index: 1,
        file: buf.as_mut_ptr(),
        max_file: buf.len() as u32,
        file_title: null_mut(),
        max_file_title: 0,
        dir: null(),
        title: title.as_ptr(),
        // Explorer, no cwd change, path exists, hide readonly, no network button,
        // no recent list, and crucially no provisional/test file creation.
        flags: 0x80000
            | 0x8
            | 0x800
            | 0x4
            | 0x20000
            | 0x02000000
            | 0x10000
            | if save { 0 } else { 0x1000 },
        offset: 0,
        ext_offset: 0,
        def_ext: ext.as_ptr(),
        data: 0,
        hook: null_mut(),
        template: null(),
        reserved: null_mut(),
        reserved_dword: 0,
        flags_ex: 0,
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };
    if ok == 0 {
        let e = unsafe { CommDlgExtendedError() };
        return if e == 0 {
            Ok(None)
        } else {
            Err(io::Error::other(format!("File dialog error {e:#x}")))
        };
    }
    let n = buf
        .iter()
        .position(|v| *v == 0)
        .ok_or_else(|| io::Error::other("Incomplete file selection"))?;
    let p = PathBuf::from(OsString::from_wide(&buf[..n]));
    checked_file(&p)?;
    Ok(Some(p))
}
#[cfg(not(windows))]
fn choose_file(_: bool, _: Option<usize>) -> io::Result<Option<std::path::PathBuf>> {
    Err(io::Error::other("Scene file dialogs require Windows."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draft_operations_preserve_selection_and_cancel_is_inert() {
        let mut d = Drafts::default();
        assert!(!d.has_changes());
        assert!(d.current().is_none());
        d.begin(Form::New);
        d.name = "Gameplay".into();
        d.apply();
        let g = d.current().unwrap().0;
        d.begin(Form::Copy(g));
        d.name = "Pause".into();
        d.apply();
        let z = d.current().unwrap().0;
        assert_ne!(z, g);
        d.move_by(-1);
        assert_eq!(d.current().unwrap().1, 0);
        d.begin(Form::Rename(z));
        d.name = "gameplay".into();
        d.apply();
        assert!(d.notice.error);
        assert_eq!(d.current().unwrap().2, "Pause");
        d.name = "Away".into();
        d.apply();
        assert_eq!(d.current().unwrap().2, "Away");
        d.begin(Form::Remove(z));
        d.form = None;
        assert_eq!(d.doc.scenes().len(), 2);
        d.begin(Form::Remove(z));
        d.apply();
        assert_eq!(d.doc.selected(), Some(g));
        d.begin(Form::Remove(g));
        d.apply();
        assert!(d.notice.error);
        assert_eq!(d.doc.scenes().len(), 1);
    }
    #[test]
    fn explicit_fixture_save_is_no_replace_and_failed_load_never_replaces_draft() {
        let base = std::env::temp_dir();
        let p = base.join(format!(
            "rcs-scene-ui-check-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(p.parent().unwrap(), base);
        std::fs::create_dir(&p).unwrap();
        let good = p.join("test.scene");
        let broken = p.join("broken.scene");
        let mut d = Drafts::default();
        d.begin(Form::New);
        d.name = "Fixture".into();
        d.apply();
        // Save/load the visible workspace's typed slots, including a non-full
        // source rectangle. This does not acquire live authority.
        use replay_clip_core::{
            scene_plan::{Fit, Layout, SourceKind, Transition},
            scene_storage::{Crop, editor::SlotChoice},
        };
        let scene = d.doc.selected().unwrap();
        let inset = Layout::new(5000, 2500, 5000, 7500, Fit::Cover).unwrap();
        let cam = d
            .doc
            .add_layer(scene, SlotChoice::New(SourceKind::Camera), inset)
            .unwrap();
        let crop = Crop::new(800, 1200, 8000, 7200).unwrap();
        d.doc.set_crop(scene, cam, crop).unwrap();
        d.doc.set_visible(scene, cam, false).unwrap();
        d.doc.set_locked(scene, cam, true).unwrap();
        d.doc
            .set_transition(scene, Transition::fade(400).unwrap())
            .unwrap();
        d.save_as(&good).unwrap();
        assert!(!d.has_changes());
        let initial = std::fs::read(&good).unwrap();
        let id = d.doc.selected().unwrap();
        d.begin(Form::Rename(id));
        d.name = "My edit".into();
        d.apply();
        assert!(d.save_as(&good).is_err());
        assert_eq!(std::fs::read(&good).unwrap(), initial);
        std::fs::write(&broken, b"not a scene").unwrap();
        assert!(d.open_file(&broken).is_err());
        assert!(d.has_changes());
        d.open_file(&good).unwrap();
        assert!(d.incoming.is_some());
        assert_eq!(d.current().unwrap().2, "My edit");
        d.incoming.take();
        assert!(d.has_changes());
        d.open_file(&good).unwrap();
        let next = d.incoming.take().unwrap();
        d.accept(next);
        assert!(!d.has_changes());
        assert_eq!(d.current().unwrap().2, "Fixture");
        assert_ne!(d.doc.selected(), Some(id));
        let restored = d.doc.scenes().next().unwrap().1;
        assert_eq!(restored.transition().duration_ms(), 400);
        assert_eq!(restored.layers().len(), 1);
        let l = &restored.layers()[0];
        assert_eq!(
            (l.kind, l.placeholder, l.layout, l.crop, l.visible, l.locked),
            (SourceKind::Camera, cam, inset, crop, false, true)
        );
        for f in [&good, &broken] {
            assert_eq!(f.parent().unwrap(), p);
            std::fs::remove_file(f).unwrap();
        }
        std::fs::remove_dir(p).unwrap();
    }
    #[test]
    fn bad_paths_are_rejected_before_reading_setup_bytes() {
        for bad in [
            "relative.scene",
            r"\\server\share\scene.scene",
            r"\\?\C:\anything.scene",
            r"C:\A\..\B.box",
            r"C:\notes.txt",
            r"C:\foo:alt.scene",
        ] {
            assert!(checked_file(Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn actual_scene_buttons_work_at_small_and_large_sizes_without_files_or_devices() {
        use egui::{Context, Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape, Vec2};
        fn collect(shape: &Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
            match shape {
                Shape::Text(t) => out.push((
                    t.galley.text().to_owned(),
                    t.galley.rect.translate(t.pos.to_vec2()),
                    clip,
                )),
                Shape::Vec(v) => {
                    for s in v {
                        collect(s, clip, out)
                    }
                }
                _ => (),
            }
        }
        fn frame(
            ctx: &Context,
            d: &mut Drafts,
            size: Vec2,
            events: Vec<Event>,
        ) -> Vec<(String, Rect, Rect)> {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| d.show(ui, None, false));
                },
            );
            let mut seen = Vec::new();
            for s in output.shapes {
                collect(&s.shape, s.clip_rect, &mut seen);
            }
            seen
        }
        fn click(ctx: &Context, d: &mut Drafts, size: Vec2, name: &str) {
            let nodes = frame(ctx, d, size, vec![]);
            let (_, rect, clip) = nodes.iter().find(|(s, _, _)| s == name).unwrap_or_else(|| {
                panic!(
                    "missing {name}: {:?}",
                    nodes.iter().map(|n| &n.0).collect::<Vec<_>>()
                )
            });
            assert!(
                clip.expand(1.).contains_rect(*rect),
                "{name} clipped: {rect:?} in {clip:?}"
            );
            let pos = rect.center();
            for pressed in [true, false] {
                frame(
                    ctx,
                    d,
                    size,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        }
        for size in [egui::vec2(680.0, 460.0), egui::vec2(1120.0, 800.0)] {
            let ctx = Context::default();
            let mut d = Drafts::default();
            click(&ctx, &mut d, size, "New scene");
            frame(&ctx, &mut d, size, vec![Event::Text("Gameplay".into())]);
            click(&ctx, &mut d, size, "Create scene");
            assert_eq!(d.current().unwrap().2, "Gameplay");
            click(&ctx, &mut d, size, "Duplicate");
            click(&ctx, &mut d, size, "Create copy");
            click(&ctx, &mut d, size, "Move up");
            assert_eq!(d.current().unwrap().1, 0);
            click(&ctx, &mut d, size, "Rename");
            d.name = "Break".into();
            frame(
                &ctx,
                &mut d,
                size,
                vec![Event::Key {
                    key: Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
            );
            assert_eq!(d.current().unwrap().2, "Break");
            click(&ctx, &mut d, size, "Remove");
            click(&ctx, &mut d, size, "Cancel");
            assert_eq!(d.doc.scenes().len(), 2);
            click(&ctx, &mut d, size, "Remove");
            click(&ctx, &mut d, size, "Confirm remove");
            assert_eq!(d.current().unwrap().2, "Gameplay");
            assert_eq!(d.doc.scenes().len(), 1);
            d.dirty = false; // mark a clean prior save without touching disk
            click(&ctx, &mut d, size, "+ Camera");
            assert!(d.has_changes());
            let l = &d.doc.scenes().next().unwrap().1.layers()[0];
            assert_eq!(l.kind, replay_clip_core::scene_plan::SourceKind::Camera);
        }
    }
}
