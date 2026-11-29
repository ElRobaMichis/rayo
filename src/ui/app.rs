//! La aplicación: une estado, vistas y acciones.

use super::actions::Action;
use super::chrome;
use super::config::{Config, FavGroup, ViewMode};
use super::design::{self, DialogW, dur, h, icon, sp, stroke, text};
use super::preview::{self, PreviewItem, Textures};
use super::state::*;
use super::theme::{self, Theme};
use super::views::{self, ColumnData, Cx, Rename};
use crate::fsx::shell::{self, FileOp};
use crate::fsx::transfer::{self, Transfers};
use crate::fsx::{self, Drive, FileEntry, Place};
use crate::index::{IndexManager, ntfs_fixed_volumes, search::now_unix};
use egui::{Frame, Id, Key, Modifiers, Panel, Sense, Ui, vec2};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::HWND;


/// Nombre sin extensión.
fn stem(p: &str) -> String {
    let n = fsx::file_name(p);
    match n.rfind('.') {
        Some(i) if i > 0 => n[..i].to_string(),
        _ => n,
    }
}

/// "x.zip" → "x (2).zip" si ya existe.
fn shell_free_name(p: &str) -> String {
    if std::path::Path::new(&fsx::long_path(p)).exists() { transfer::free_name(p) } else { p.to_string() }
}

/// Algo que se puede deshacer con Ctrl+Z.
enum Undo {
    Rename { dir: String, old: String, new: String },
    /// Renombrado en lote: (viejo, nuevo).
    Batch { dir: String, pairs: Vec<(String, String)> },
    /// Lo enviado a la papelera y cuándo (FILETIME).
    Recycle(Vec<String>, u64),
    /// Copias creadas (se mandan a la papelera).
    Copied(Vec<String>),
    /// Movimientos: (dónde estaba, dónde quedó).
    Moved(Vec<(String, String)>),
    NewFolder(String),
}

/// Un aviso flotante (4.12).
struct ToastMsg {
    text: String,
    tone: design::Tone,
    /// Tecla en línea al final («Ctrl Z»).
    keys: &'static str,
    /// Botón fantasma («Deshacer») y lo que hace.
    action: Option<(String, Action)>,
    at: f64,
}

impl ToastMsg {
    /// 2,5 s; 4 s si es un error o trae una acción.
    fn life(&self) -> f64 {
        if self.tone == design::Tone::Danger || self.action.is_some() { 4.0 } else { super::motion::TOAST }
    }
}

pub struct App {
    t: Theme,
    cfg: Config,
    mgr: Arc<IndexManager>,
    dirs: DirCache,
    tabs: Vec<Tab>,
    cur: usize,
    next_id: u64,
    search: SearchWorker,
    tex: Textures,
    drives: Arc<Mutex<Vec<Drive>>>,
    places: Vec<Place>,
    /// Vista rápida (barra espaciadora), en su propia ventana.
    ql: super::ql::QuickLook,
    /// Texto de lo que muestra la Vista rápida (más largo que el del panel): (ruta, texto).
    ql_text: Option<(String, Option<Arc<str>>)>,
    rename: Option<Rename>,
    group_edit: Option<(usize, String)>,
    /// Grupo de favoritos recién creado o nombrado (cuál, cuándo): crece en la barra lateral.
    group_born: Option<(usize, f64)>,
    toast: Option<ToastMsg>,
    /// Si en el cuadro anterior había un diálogo modal (al abrirse uno se descarta el aviso).
    modal_seen: bool,
    hwnd: Option<HWND>,
    watched_sig: u64,
    /// Cuándo se anotó por última vez en el diagnóstico que cambió cada carpeta.
    diag_dirty: std::collections::HashMap<String, std::time::Instant>,
    epoch_seen: u64,
    cut: Vec<String>,
    text_cache: Option<(String, Option<Arc<str>>)>,
    paste_latch: bool,
    /// Menú nativo pendiente: se muestra un cuadro después, cuando el menú propio ya se cerró.
    pending_menu: Option<(Vec<String>, (i32, i32), u8)>,
    /// Monitor de rendimiento (F12): tiempos de los últimos cuadros.
    perf: Option<std::collections::VecDeque<(f64, f32)>>,
    /// Resultado de instalar o quitar el servicio (llega desde otro hilo).
    service_result: Arc<Mutex<Option<String>>>,
    /// Carpetas recargadas para confirmar que algo desapareció: ruta → generación.
    prune_check: std::collections::HashMap<String, u64>,
    /// Pestaña actual de cada panel (índices en `tabs`). Siempre `cur == pane[focus]`.
    pane: [usize; 4],
    focus: usize,
    /// Dónde se dibujó cada panel en el cuadro anterior (para enfocarlo con un clic).
    pane_rects: [egui::Rect; 4],
    /// Cola de copias propia.
    xfer: Arc<Transfers>,
    show_transfers: bool,
    palette: super::commands::Palette,
    /// Herramientas abiertas: renombrado masivo (diálogo), duplicados y comparación (en una pestaña).
    batch: Option<super::tools::BatchRename>,
    undo: Vec<Undo>,
    /// Copias o movimientos en curso que se podrán deshacer al terminar: (trabajo, es mover).
    awaiting: Vec<(u64, bool)>,
    /// Archivos arrastrados fuera de la ventana: se entregan al arrastre de Windows al final del cuadro.
    drag_out: Option<Vec<String>>,
    /// Copias temporales de archivos de adentro de comprimidos (para la vista previa):
    /// ruta → None mientras se extrae, Some(resultado) al terminar.
    extracted: Arc<Mutex<std::collections::HashMap<String, Option<Option<String>>>>>,
    /// Precalentar fotos para la Vista rápida: el elemento enfocado y desde cuándo; la foto que
    /// se ve en ella y sus vecinas (se recalculan al cambiar).
    warm_focus: (String, f64),
    warm_near: (String, Vec<String>),
    /// Visores de vista previa de Windows (Word, Excel…) en el panel.
    prevhost: Option<super::prevhost::PreviewHost>,
    /// Audio y video de la Vista rápida.
    player: Option<fsx::media::Player>,
    /// "¿Quién lo está usando?"
    locks: Option<super::tools::LocksDialog>,
    /// Lo que quedó sin borrar porque otro programa lo tiene abierto: (rutas, definitivo).
    lock_report: Arc<Mutex<Option<(Vec<String>, bool)>>>,
    /// Carpetas abiertas en alguna pestaña que se están moviendo: (de, a, hasta cuándo esperar).
    /// Al terminar, la pestaña las sigue a su lugar nuevo.
    follow_moves: Vec<(String, String, f64)>,
    /// Diálogo para hacer (o dejar de hacer) de Rayo el explorador predeterminado:
    /// Some(iniciar con Windows) mientras está abierto.
    default_dlg: Option<bool>,
    /// El diálogo de idioma, abierto.
    lang_dlg: Option<super::language::LangDialog>,
    /// Espacio libre de la fila de arriba en este cuadro (hace de barra de título).
    caption: Vec<egui::Rect>,
    /// Primera vez sin instalar: preguntar si instalar o usar sin instalar.
    first_run: bool,
    /// "Continuar como administrador": qué no se pudo hacer y por qué.
    admin: Option<(String, crate::admin::AdminOp)>,
    /// Lo que quedó sin hacer por permisos en otro hilo (p. ej. al borrar).
    admin_report: Arc<Mutex<Option<crate::admin::AdminOp>>>,
    /// Ventana para elegir los botones de la barra.
    toolbar_dlg: bool,
    /// Estante: archivos juntados de varias carpetas para llevarlos juntos.
    shelf: Vec<String>,
    /// Carpetas de la nube de este equipo.
    clouds: Vec<(String, String)>,
    /// Formulario de conexión abierto: (índice si se edita, datos, contraseña, recordarla, error).
    conn_form: Option<(Option<usize>, fsx::remote::Connection, String, bool, String)>,
    /// Resultado de una conexión hecha en otro hilo: (índice, carpeta o error).
    conn_result: Arc<Mutex<Option<(usize, Result<String, String>)>>>,
    /// Terminal integrada (abajo), si tiene el teclado, su alto y dónde se dibujó.
    terminal: Option<super::terminal::Terminal>,
    term_focus: bool,
    term_h: f32,
    term_rect: egui::Rect,
    /// Última carpeta registrada en las recientes (para la paleta).
    last_dir: String,
    /// Secuencia de teclas en curso para los atajos propios (combinaciones, cuándo la última).
    key_seq: (Vec<String>, f64),
    /// Selección para la que se lee por adelantado el menú de Windows: (rutas, desde cuándo, pedido).
    menu_prefetch: (Vec<String>, f64, bool),
    /// "¿Borrar para siempre?": lo que espera confirmación.
    confirm_delete: Option<Vec<String>>,
    /// Borrados para siempre en curso (trabajo, rutas): al terminar se revisa qué quedó y por qué.
    deleting: Vec<(u64, Vec<String>)>,
    /// El menú de Windows (opciones de otras apps) para el clic derecho.
    shell_menus: Option<fsx::ctxmenu::ShellMenus>,
    /// El menú de clic derecho abierto (en sus propias ventanas).
    menu: Option<MenuWin>,
    /// Copias / movimientos en curso, por si fallan por permisos: (trabajo, origen, destino, mover).
    admin_watch: Vec<(u64, Vec<String>, String, bool)>,
    /// Diálogo "Seleccionar por patrón": (patrón, sumar a la selección, primer cuadro).
    pattern: Option<(String, bool, bool)>,
    hash: Option<super::tools::HashDialog>,
}

/// Destello de la etiqueta de un grupo de pestañas (al crearlo, plegarlo, desplegarlo o recibir una
/// pestaña): `chrome` lo pinta mientras dura.
fn pulse_group(ctx: &egui::Context, g: u64) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(Id::new(("tabgroup-pulse", g)), now));
}

fn hwnd_of(h: &impl raw_window_handle::HasWindowHandle) -> Option<HWND> {
    match h.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(w) => Some(HWND(w.hwnd.get() as *mut _)),
        _ => None,
    }
}

/// Menús nativos de Windows en tema oscuro/claro (uxtheme, ordinales 135 y 136).
fn native_menu_theme(dark: bool) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::{PCSTR, w};
    unsafe {
        let Ok(lib) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(set_mode) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let f: extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
            f(if dark { 2 } else { 3 });
        }
        if let Some(flush) = GetProcAddress(lib, PCSTR(136 as *const u8)) {
            let f: extern "system" fn() = std::mem::transmute(flush);
            f();
        }
    }
}

fn dark_title_bar(hwnd: HWND, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let v: i32 = dark as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, 4);
    }
}

fn spawn_drive_watcher(drives: Arc<Mutex<Vec<Drive>>>, wake: Wake) {
    std::thread::Builder::new()
        .name("unidades".into())
        .spawn(move || {
            let mut mask = 0u32;
            let mut last_full = std::time::Instant::now();
            loop {
                let m = fsx::drive_mask();
                if m != mask || last_full.elapsed().as_secs() > 30 {
                    mask = m;
                    last_full = std::time::Instant::now();
                    let list = fsx::list_drives();
                    let changed = {
                        let cur = drives.lock();
                        cur.len() != list.len()
                            || cur.iter().zip(&list).any(|(a, b)| a.letter != b.letter || a.label != b.label || a.free / 100_000_000 != b.free / 100_000_000)
                    };
                    if changed {
                        *drives.lock() = list;
                        wake();
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
        })
        .ok();
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        crate::index::mem_log("app: inicio");
        if std::env::var_os("RAYO_DEBUG").is_some() {
            std::thread::spawn(|| {
                for i in 0..16 {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    crate::index::mem_log(&format!("t+{:.1}s", (i + 1) as f32 * 0.5));
                }
            });
        }
        let cfg = Config::load();
        crate::i18n::init(cfg.lang.as_deref());
        // Explorador predeterminado: corregir la ruta si Rayo se movió y vigilar el Explorador.
        // (RAYO_PRUEBA_VIGIA=1 prende solo el vigía, sin tocar el registro: para probarlo.)
        let owns = crate::install::owns_registrations();
        if cfg.default_explorer && owns {
            std::thread::spawn(|| crate::integration::refresh(&crate::integration::REAL));
        }
        // Inicio con Windows apuntando a este Rayo (si se movió o se instaló).
        if cfg.start_with_windows && owns {
            let _ = crate::instance::set_autostart(true);
        }
        let cfg_portable = cfg.portable;
        if cfg.default_explorer || std::env::var_os("RAYO_PRUEBA_VIGIA").is_some() {
            crate::integration::watch(true);
        }
        let t = Theme::get(cfg.dark);
        theme::setup_fonts(&ctx);
        super::motion::init();
        theme::apply_style(&ctx, &t);
        views::set_columns(cfg.columns);
        views::set_extra_columns(&cfg.extra_columns);
        crate::diag::log(&format!("Rayo {} abierto", env!("CARGO_PKG_VERSION")));
        // El doble clic dura lo que diga Windows (egui usa 0,3 s; Windows, 0,5 s por defecto).
        let dbl = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() } as f64 / 1000.0;
        ctx.options_mut(|o| o.input_options.max_double_click_delay = dbl.clamp(0.2, 1.0));
        let hwnd = hwnd_of(cc);
        if let Some(h) = hwnd {
            dark_title_bar(h, cfg.dark);
        }
        native_menu_theme(cfg.dark);
        let wake: Wake = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        fsx::props::set_wake(wake.clone());
        fsx::dirsize::set_wake(wake.clone());
        fsx::git::set_wake(wake.clone());
        fsx::assoc::set_wake(wake.clone());
        // Ctrl+G en un diálogo de Abrir / Guardar lo lleva a la carpeta de Rayo.
        crate::quickswitch::start();
        if let Some(h) = hwnd {
            let w = wake.clone();
            crate::instance::listen(h, move || w());
            let w = wake.clone();
            super::win::install(h, move || w(), [t.bg.r(), t.bg.g(), t.bg.b()]);
            super::win::set_icons(h);
        }
        // Los primeros instantes se repinta seguido (ver `win`).
        super::win::burst(800);
        let prevhost = hwnd.map(|h| {
            let host = super::prevhost::PreviewHost::new(h, wake.clone());
            host.set_background([t.sidebar.r(), t.sidebar.g(), t.sidebar.b()]);
            host
        });
        let player = hwnd.map(|h| fsx::media::Player::new(h, wake.clone()));
        let mgr = IndexManager::new(&ntfs_fixed_volumes());
        *mgr.wake.write() = Some(wake.clone());
        mgr.start();
        let dirs = DirCache::new(mgr.clone(), wake.clone());
        let search = SearchWorker::new(mgr.clone(), wake.clone());
        let tex = Textures::new(fsx::thumbs::ThumbLoader::new(wake.clone()));
        let xfer = {
            let mgr = mgr.clone();
            Arc::new(Transfers::new(
                wake.clone(),
                Arc::new(move |dirs: Vec<String>| {
                    // Recargar las carpetas que cambiaron (también si no están indexadas).
                    mgr.dirty.lock().extend(dirs.iter().map(|d| d.to_lowercase()));
                    mgr.wake_ui();
                }),
            ))
        };
        // Una versión más nueva puede pedir el lugar: no cerrarse a mitad de una copia.
        {
            let x = xfer.clone();
            crate::instance::set_busy_check(move || x.active());
        }
        std::thread::spawn(fsx::archive::clean_temp);
        fsx::shellnew::preload();
        let drives = Arc::new(Mutex::new(fsx::list_drives()));
        let shell_menus = hwnd.map(|h| fsx::ctxmenu::ShellMenus::new(h, wake.clone()));
        spawn_drive_watcher(drives.clone(), wake);
        let places = fsx::known_places();
        let home = places.first().map(|p| p.path.clone()).unwrap_or_else(|| "C:\\".into());
        // Pestañas de cada panel (si no hay guardadas, una en Inicio).
        let mut tabs: Vec<Tab> = Vec::new();
        let mut next_id = 1;
        let mut pane = [0usize; 4];
        let no_groups: Vec<u64> = Vec::new();
        for (p, (list, active)) in [(&cfg.tabs, cfg.active_tab), (&cfg.tabs_right, cfg.active_right), (&cfg.tabs_bottom_left, cfg.active_bottom_left), (&cfg.tabs_bottom_right, cfg.active_bottom_right)].into_iter().enumerate() {
            let first = tabs.len();
            let groups_of = match p {
                0 => &cfg.tab_group_of,
                1 => &cfg.tab_group_of_right,
                2 => &cfg.tab_group_of_bottom_left,
                3 => &cfg.tab_group_of_bottom_right,
                _ => &no_groups,
            };
            for (k, path) in list.iter().enumerate() {
                // Una carpeta de red que no contesta (VPN apagada) se conserva: mostrará su error al listar,
                // pero no deja a Rayo sin ventana esperando a la red.
                if fsx::probe_dir(path, 250) != Some(false) {
                    let mut t = Tab::new(next_id, path);
                    t.pane = p as u8;
                    t.group = groups_of.get(k).copied().filter(|g| cfg.tab_groups.iter().any(|x| x.id == *g)).unwrap_or(0);
                    tabs.push(t);
                    next_id += 1;
                }
            }
            if tabs.len() == first {
                let mut t = Tab::new(next_id, &home);
                t.pane = p as u8;
                tabs.push(t);
                next_id += 1;
            }
            pane[p] = first + active.min(tabs.len() - first - 1);
        }
        let mut cur = pane[0];
        // Si se abrió con una ruta como argumento: abrir esa carpeta (o mostrar ese archivo) en una pestaña nueva.
        if let Some(p) = crate::instance::path_from_args() {
            let mut t = Tab::new(next_id, &p);
            if fsx::probe_dir(&p, 300) == Some(false) && fsx::archive::split(&p).is_none() {
                t.reveal(&p);
            }
            tabs.insert(pane[0] + 1, t);
            next_id += 1;
            cur = pane[0] + 1;
            for q in pane.iter_mut().skip(1) {
                if *q >= cur {
                    *q += 1;
                }
            }
            pane[0] = cur;
        }
        let mut app = App {
            t,
            cfg,
            mgr,
            dirs,
            tabs,
            cur,
            next_id,
            search,
            tex,
            drives,
            places,
            ql: Default::default(),
            ql_text: None,
            rename: None,
            group_edit: None,
            group_born: None,
            toast: None,
            modal_seen: false,
            hwnd,
            watched_sig: 0,
            diag_dirty: std::collections::HashMap::new(),
            epoch_seen: 0,
            cut: Vec::new(),
            text_cache: None,
            paste_latch: false,
            pending_menu: None,
            perf: None,
            prune_check: Default::default(),
            service_result: Default::default(),
            pane,
            focus: 0,
            pane_rects: [egui::Rect::NOTHING; 4],
            xfer,
            show_transfers: false,
            palette: Default::default(),
            batch: None,
            undo: Vec::new(),
            awaiting: Vec::new(),
            drag_out: None,
            extracted: Default::default(),
            warm_focus: (String::new(), 0.0),
            warm_near: (String::new(), Vec::new()),
            prevhost,
            player,
            locks: None,
            lock_report: Default::default(),
            follow_moves: Vec::new(),
            default_dlg: None,
            lang_dlg: None,
            caption: Vec::new(),
            first_run: !crate::install::is_installed() && !crate::install::is_installed_copy() && !cfg_portable,
            admin: None,
            admin_report: Default::default(),
            menu_prefetch: (Vec::new(), 0.0, false),
            last_dir: String::new(),
            toolbar_dlg: false,
            shelf: Vec::new(),
            clouds: fsx::remote::cloud_folders(),
            conn_form: None,
            conn_result: Default::default(),
            terminal: None,
            term_focus: false,
            term_h: 260.0,
            term_rect: egui::Rect::NOTHING,
            key_seq: (Vec::new(), 0.0),
            confirm_delete: None,
            deleting: Vec::new(),
            admin_watch: Vec::new(),
            shell_menus,
            menu: None,
            pattern: None,
            hash: None,
        };
        // Desde aquí, el orden del vector es el que se ve.
        app.normalize_tab_order();
        app.warm_start();
        app
    }

    /// Ordena `tabs` como se ven en la barra (por panel; las de un grupo juntas, en el lugar de la
    /// primera) y rehace `pane` y `cur` por id. Así orden visible = orden del vector = orden
    /// guardado, y Ctrl+Tab recorre lo que se ve.
    fn normalize_tab_order(&mut self) {
        let keys: Vec<(u8, u64)> = self.tabs.iter().map(|t| (t.pane, if t.group != 0 && self.cfg.tab_groups.iter().any(|g| g.id == t.group) { t.group } else { 0 })).collect();
        let perm = chrome::visible_order(&keys);
        if perm.len() != self.tabs.len() || perm.iter().enumerate().all(|(k, &i)| k == i) {
            return;
        }
        let (pane_ids, cur_id) = self.tab_ids();
        let mut old: Vec<Option<Tab>> = std::mem::take(&mut self.tabs).into_iter().map(Some).collect();
        self.tabs = perm.iter().filter_map(|&i| old[i].take()).collect();
        self.reindex(pane_ids, cur_id);
    }

    /// Ids de la pestaña actual de cada panel y de la enfocada (para rehacer los índices después
    /// de reordenar).
    fn tab_ids(&self) -> ([u64; 4], u64) {
        (self.pane.map(|k| self.tabs.get(k).map_or(0, |t| t.id)), self.tabs.get(self.cur).map_or(0, |t| t.id))
    }

    fn reindex(&mut self, pane_ids: [u64; 4], cur_id: u64) {
        let at = |id: u64| self.tabs.iter().position(|t| t.id == id);
        let pane = pane_ids.map(|id| at(id).unwrap_or(0));
        self.pane = pane;
        self.cur = at(cur_id).unwrap_or(self.pane[self.focus]);
    }

    /// Lleva la pestaña `id` al panel `pane`, antes de `before` (None = al final), en el grupo
    /// `group`. Queda activa y su panel toma el foco. Si deja su panel, ahí pasa a la vecina (la de
    /// la izquierda; si no hay, la de la derecha); si era la única, el panel recibe una pestaña nueva
    /// en la misma carpeta.
    fn move_tab(&mut self, ctx: &egui::Context, id: u64, pane: usize, before: Option<u64>, group: u64) {
        let Some(i) = self.tabs.iter().position(|t| t.id == id) else { return };
        let pane = pane.min(3);
        let group = if self.cfg.tab_groups.iter().any(|g| g.id == group) { group } else { 0 };
        let origin = self.tabs[i].pane as usize;
        let (mut pane_ids, _) = self.tab_ids();
        if origin != pane && pane_ids[origin] == id {
            let mine = self.tabs_of(origin);
            let k = mine.iter().position(|&x| x == i).unwrap_or(0);
            let next = if k > 0 { mine.get(k - 1) } else { mine.get(1) };
            pane_ids[origin] = next.map_or(0, |&j| self.tabs[j].id);
        }
        let mut t = self.tabs.remove(i);
        let path = t.path().to_string();
        t.pane = pane as u8;
        t.group = group;
        let at = match before.filter(|&b| b != id).and_then(|b| self.tabs.iter().position(|x| x.id == b && x.pane as usize == pane)) {
            Some(k) => k,
            None => self.tabs.iter().rposition(|x| x.pane as usize == pane).map_or(self.tabs.len(), |k| k + 1),
        };
        self.tabs.insert(at, t);
        pane_ids[pane] = id;
        if origin != pane && !self.tabs.iter().any(|x| x.pane as usize == origin) {
            let nid = self.next_id;
            self.next_id += 1;
            let mut nt = Tab::new(nid, &path);
            nt.pane = origin as u8;
            self.tabs.push(nt);
            pane_ids[origin] = nid;
        }
        self.reindex(pane_ids, id);
        self.normalize_tab_order();
        self.set_focus(pane);
        if group != 0 {
            pulse_group(ctx, group);
        }
        self.save_cfg();
    }

    fn tab(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    fn set_focus(&mut self, p: usize) {
        let p = p.min(self.panes() - 1);
        self.focus = p;
        self.cur = self.pane[p];
    }

    /// Cuántos paneles se ven: 1, 2 (dividida) o 4 (2 × 2).
    fn panes(&self) -> usize {
        if !self.cfg.split {
            1
        } else if self.cfg.quad {
            4
        } else {
            2
        }
    }

    /// El panel "de enfrente" del enfocado (el de al lado, en la misma fila).
    fn other_pane(&self) -> Option<usize> {
        match self.panes() {
            1 => None,
            2 => Some(1 - self.focus),
            _ => Some(self.focus ^ 1),
        }
    }

    /// Que el panel `p` tenga al menos una pestaña (empieza en la carpeta actual).
    fn ensure_pane(&mut self, p: usize) {
        if self.tabs.iter().any(|t| t.pane as usize == p) {
            if self.tabs[self.pane[p]].pane as usize != p {
                self.pane[p] = self.tabs_of(p)[0];
            }
            return;
        }
        let path = self.tabs[self.cur].path().to_string();
        let id = self.next_id;
        self.next_id += 1;
        let mut t = Tab::new(id, &path);
        t.pane = p as u8;
        self.tabs.push(t);
        self.pane[p] = self.tabs.len() - 1;
    }

    /// Índices de las pestañas de un panel, en orden.
    fn tabs_of(&self, p: usize) -> Vec<usize> {
        (0..self.tabs.len()).filter(|&i| self.tabs[i].pane as usize == p).collect()
    }

    /// Carpeta del panel de enfrente (solo con la vista dividida).
    fn other_path(&self) -> Option<String> {
        self.other_pane().map(|o| self.tabs[self.pane[o]].path().to_string())
    }

    /// Contexto actual para los comandos: selección del panel enfocado y su carpeta.
    fn target(&self) -> super::commands::Target {
        let tab = &self.tabs[self.cur];
        let paths = if tab.tool.is_some() {
            Vec::new()
        } else if tab.search.active() {
            tab.search.results.as_ref().and_then(|r| r.row(tab.search.cursor)).map(|r| vec![r.path()]).unwrap_or_default()
        } else {
            tab.selected_paths()
        };
        let single_dir = paths.len() == 1 && std::path::Path::new(&fsx::long_path(&paths[0])).is_dir();
        super::commands::Target { paths, dir: tab.active_col().path.clone(), single_dir, split: self.cfg.split }
    }

    /// Pone en la cola una copia o un movimiento, sin pedir nada si todo es obvio.
    fn transfer(&mut self, ctx: &egui::Context, paths: Vec<String>, dest: String, mv: bool) {
        // Soltar algo en la carpeta donde ya está no hace nada.
        let paths: Vec<String> = paths.into_iter().filter(|p| !fsx::parent_of(p).is_some_and(|d| d.eq_ignore_ascii_case(&dest))).collect();
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        if paths.iter().any(|p| fsx::archive::is_inside(p)) {
            // Sacar de un comprimido es extraer (el comprimido no se modifica).
            let id = self.xfer.enqueue_extract(paths, Vec::new(), dest.clone());
            self.awaiting.push((id, false));
            self.toast(ctx, tp!(n, "app.extrayendo_a", destino = fsx::file_name(&dest)));
            return;
        }
        self.enqueue_transfer(ctx, paths, &dest, mv);
        self.toast_ok(ctx, if mv { tp!(n, "app.moviendo_a", destino = fsx::file_name(&dest)) } else { tp!(n, "app.copiando_a", destino = fsx::file_name(&dest)) });
    }

    /// Antes de borrar, mover o renombrar: que ningún visor (Office, PDF) ni el reproductor de
    /// la Vista rápida tenga tomado el archivo.
    fn release_previews(&self, paths: &[String]) {
        if let Some(h) = &self.prevhost {
            h.release(paths);
        }
        if let Some(p) = &self.player {
            p.release(paths);
        }
        for p in paths {
            fsx::pdf::forget(p);
        }
    }

    /// Lo común a pegar, arrastrar y enviar al otro panel: suelta la vista previa de lo que se
    /// mueve, hace que las pestañas abiertas en una carpeta movida la sigan, ofrece repetir como
    /// administrador si Windows no deja, y recarga el destino.
    fn enqueue_transfer(&mut self, ctx: &egui::Context, paths: Vec<String>, dest: &str, mv: bool) {
        if mv {
            self.release_previews(&paths);
            let now = ctx.input(|i| i.time);
            for p in &paths {
                let to = fsx::join(dest, &fsx::file_name(p));
                if to.eq_ignore_ascii_case(p) {
                    continue;
                }
                let pl = p.to_lowercase();
                let open = self.tabs.iter().any(|t| t.cols.iter().any(|c| {
                    let l = c.path.to_lowercase();
                    l == pl || l.starts_with(&format!("{pl}\\"))
                }));
                if open {
                    self.follow_moves.push((p.clone(), to, now + 120.0));
                }
            }
        }
        // Todo ya en el destino (pegar en la misma carpeta crea "nombre (2)"): el reintento como
        // administrador no sabría hacer eso, así que no se ofrece.
        let all_here = paths.iter().all(|p| fsx::parent_of(p).is_some_and(|d| d.eq_ignore_ascii_case(dest)));
        let id = self.xfer.enqueue(if mv { transfer::Op::Move } else { transfer::Op::Copy }, paths.clone(), dest.to_string());
        self.awaiting.push((id, mv));
        if !all_here {
            self.admin_watch.push((id, paths, dest.to_string(), mv));
        }
        self.dirs.reload(dest);
    }

    fn toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast_tone(ctx, design::Tone::Neutral, msg);
    }

    /// Aviso de algo que salió bien (copias, renombrados).
    fn toast_ok(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast_tone(ctx, design::Tone::Ok, msg);
    }

    /// Aviso de algo que no se pudo hacer.
    fn toast_err(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        self.toast_tone(ctx, design::Tone::Danger, msg);
    }

    fn toast_tone(&mut self, ctx: &egui::Context, tone: design::Tone, msg: impl Into<String>) {
        self.toast_with(ctx, ToastMsg { text: msg.into(), tone, keys: "", action: None, at: 0.0 });
    }

    fn toast_with(&mut self, ctx: &egui::Context, mut m: ToastMsg) {
        m.at = ctx.input(|i| i.time);
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(m.life() + 0.1));
        self.toast = Some(m);
    }

    fn save_cfg(&mut self) {
        for p in 0..4 {
            // Las pestañas de herramientas no se guardan (la papelera sí: se guarda su carpeta).
            let idx: Vec<usize> = self
                .tabs_of(p)
                .into_iter()
                .filter(|&i| matches!(self.tabs[i].tool.as_deref(), None | Some(super::tools::Tool::Recycle(_))))
                .collect();
            let paths: Vec<String> = idx.iter().map(|&i| self.tabs[i].path().to_string()).collect();
            let groups: Vec<u64> = idx.iter().map(|&i| self.tabs[i].group).collect();
            let active = idx.iter().position(|&i| i == self.pane[p]).unwrap_or(0);
            match p {
                0 => {
                    self.cfg.tabs = paths;
                    self.cfg.active_tab = active;
                    self.cfg.tab_group_of = groups;
                }
                1 => {
                    self.cfg.tabs_right = paths;
                    self.cfg.active_right = active;
                    self.cfg.tab_group_of_right = groups;
                }
                2 => {
                    self.cfg.tabs_bottom_left = paths;
                    self.cfg.active_bottom_left = active;
                    self.cfg.tab_group_of_bottom_left = groups;
                }
                _ => {
                    self.cfg.tabs_bottom_right = paths;
                    self.cfg.active_bottom_right = active;
                    self.cfg.tab_group_of_bottom_right = groups;
                }
            }
        }
        // Grupos que quedaron sin pestañas.
        let used: Vec<u64> = self.tabs.iter().map(|t| t.group).collect();
        self.cfg.tab_groups.retain(|g| used.contains(&g.id));
        self.cfg.save();
    }

    fn view_of(&mut self, path: &str) -> Arc<Vec<FileEntry>> {
        // En vista plana, la carpeta de la pestaña se lista con todas sus subcarpetas.
        let tab = &self.tabs[self.cur];
        // Con carpetas desplegadas (vista de detalles), la lista es el árbol.
        if self.cfg.view == ViewMode::Details && !tab.flat && path == tab.path() {
            if let Some(c) = tab.cols.last().filter(|c| !c.expanded.is_empty()) {
                let exp = c.expanded.clone();
                return self.dirs.tree(path, &exp, self.cfg.sort, self.cfg.sort_desc, self.cfg.show_hidden);
            }
        }
        let key = if tab.flat && path == tab.path() { format!("{}{path}", fsx::FLAT_KEY) } else { path.to_string() };
        self.dirs.view(&key, self.cfg.sort, self.cfg.sort_desc, self.cfg.show_hidden)
    }

    /// Lista visible de la columna activa (con el filtro escrito aplicado).
    fn active_list(&mut self) -> (usize, String, Arc<Vec<FileEntry>>) {
        let (ci, path, filter) = {
            let tab = &self.tabs[self.cur];
            (tab.active.min(tab.cols.len() - 1), tab.active_col().path.clone(), crate::index::store::search_key(tab.filter.trim()))
        };
        let list = self.view_of(&path);
        if filter.is_empty() {
            return (ci, path, list);
        }
        let filtered = list.iter().filter(|e| crate::index::store::search_key(&e.name).contains(&filter)).cloned().collect();
        (ci, path, Arc::new(filtered))
    }

    fn entry_in(&mut self, dir: &str, name: &str) -> Option<FileEntry> {
        self.view_of(dir).iter().find(|e| e.name == name).cloned()
    }

    // ------------------------------------------------------------ sondeos

    fn poll(&mut self, ctx: &egui::Context) {
        self.dirs.poll();
        self.tex.poll(ctx);
        while let Ok(r) = self.search.rx.try_recv() {
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == r.tab) {
                if r.seq == tab.search.seq {
                    let reset = tab.search.results.as_ref().is_none_or(|old| old.query != r.results.query);
                    tab.search.results = Some(r.results);
                    if reset {
                        tab.search.cursor = 0;
                        tab.search.scroll_to_cursor = true;
                    }
                }
            }
        }
        // Carpetas visibles que cambiaron en disco.
        let dirty: Vec<String> = std::mem::take(&mut *self.mgr.dirty.lock());
        if !dirty.is_empty() {
            // Al registro, como mucho una vez cada 5 s por carpeta (una descarga avisa en cada escritura).
            let now = std::time::Instant::now();
            for d in &dirty {
                if self.diag_dirty.get(d).is_none_or(|t| now.duration_since(*t).as_secs() >= 5) {
                    self.diag_dirty.insert(d.clone(), now);
                    crate::diag::log(&format!("cambió en disco: «{d}»"));
                }
            }
            let inside = |k: &str| {
                let k = k.to_lowercase();
                match k.strip_prefix(fsx::FLAT_KEY) {
                    // "c:\proyectos2" no está dentro de "c:\proyectos".
                    Some(root) => dirty.iter().any(|d| d.strip_prefix(root).is_some_and(|r| r.is_empty() || r.starts_with('\\') || root.ends_with('\\'))),
                    None => dirty.contains(&k),
                }
            };
            let keys: Vec<String> = self.dirs.map.keys().filter(|k| inside(k)).cloned().collect();
            for k in keys {
                self.dirs.reload(&k);
            }
        }
        // Índice reemplazado: actualizar tamaños de carpetas y búsquedas.
        let epoch: u64 = self.mgr.slots.iter().map(|s| s.epoch.load(Ordering::Relaxed)).sum();
        if epoch != self.epoch_seen {
            self.epoch_seen = epoch;
            self.dirs.reload_all();
            for t in &mut self.tabs {
                t.search.sent = None;
            }
        }
    }

    /// Si algo seleccionado desapareció (borrado, movido), limpia la selección y
    /// cierra las columnas que dependían de ello.
    fn prune_missing(&mut self) {
        let tab = &mut self.tabs[self.cur];
        let mut reload = Vec::new();
        let last = tab.cols.len() - 1;
        for i in 0..tab.cols.len() {
            // En vista plana, la última columna se compara con la lista plana.
            let path = if tab.flat && i == last { format!("{}{}", fsx::FLAT_KEY, tab.cols[i].path) } else { tab.cols[i].path.clone() };
            let Some(st) = self.dirs.map.get(&path) else { continue };
            let Some(raw) = st.raw.clone().filter(|_| !st.loading) else { continue };
            let generation = st.generation;
            let col = &mut tab.cols[i];
            // Lo de una carpeta desplegada en la lista ("sub\archivo") no está en esta carpeta: se
            // revisa contra la lista desplegada (si ya no está ahí, es porque se plegó o desapareció).
            let tree: Option<Arc<Vec<FileEntry>>> = (!tab.flat && !col.expanded.is_empty()).then(|| self.dirs.tree(&col.path, &col.expanded.clone(), self.cfg.sort, self.cfg.sort_desc, self.cfg.show_hidden));
            // En vista plana, los nombres "sub\archivo" son de la propia lista plana.
            let in_flat = tab.flat && i == last;
            // Con mucho seleccionado, buscar uno por uno en la lista costaría selección × lista.
            let names: Option<std::collections::HashSet<&str>> = (col.multi.len() > 32).then(|| raw.iter().map(|e| e.name.as_str()).collect());
            let in_raw = |n: &str| names.as_ref().map_or_else(|| raw.iter().any(|e| e.name == n), |s| s.contains(n));
            let present = |n: &str| if n.contains('\\') && !in_flat { tree.as_ref().is_some_and(|t| t.iter().any(|e| e.name == n)) } else { in_raw(n) };
            col.multi.retain(|n| present(n));
            let Some(c) = col.cursor.clone() else { continue };
            // Una carpeta que se está moviendo: la pestaña la va a seguir, no cerrarla.
            let moving = fsx::join(&col.path, &c);
            if self.follow_moves.iter().any(|(from, ..)| from.eq_ignore_ascii_case(&moving)) {
                continue;
            }
            if present(&c) {
                self.prune_check.remove(&path);
                continue;
            }
            // Falta: primero recargar; si tras la recarga sigue faltando, limpiar.
            match self.prune_check.get(&path) {
                Some(&g) if generation > g => {
                    self.prune_check.remove(&path);
                    col.cursor = None;
                    tab.cols.truncate(i + 1);
                    tab.active = tab.active.min(i);
                    break;
                }
                Some(_) => {}
                None => {
                    self.prune_check.insert(path.clone(), generation);
                    reload.push(path);
                }
            }
        }
        for p in reload {
            self.dirs.reload(&p);
        }
    }

    fn dispatch_search(&mut self) {
        let tab = &mut self.tabs[self.cur];
        if !tab.search.active() {
            tab.search.results = None;
            tab.search.sent = None;
            return;
        }
        let text = tab.search.text.trim().to_string();
        // Al cambiar el texto se vuelve a mostrar primero lo mejor (rápido).
        if tab.search.sent.as_ref().is_some_and(|k| k.0 != text) {
            tab.search.want_full = false;
        }
        let opts = tab.search.opts();
        let key = (text, tab.search.here, tab.path().to_string(), opts.sort, opts.desc, opts.limit.is_none());
        if tab.search.sent.as_ref() != Some(&key) {
            tab.search.seq += 1;
            let within = if key.1 { Some(key.2.clone()) } else { None };
            let _ = self.search.tx.send(SearchReq { tab: tab.id, seq: tab.search.seq, text: key.0.clone(), within, opts });
            tab.search.sent = Some(key);
        }
    }

    /// Si alguna pestaña muestra una etiqueta, que vuelva a buscar (se acaba de poner o quitar).
    fn refresh_tag_search(&mut self) {
        for t in &mut self.tabs {
            if fsx::tags::query_color(&t.search.text).is_some() {
                t.search.sent = None;
            }
        }
    }

    /// Avisa al índice qué carpetas se están mostrando.
    fn update_watched(&mut self) {
        use std::hash::{Hash, Hasher};
        let visible: Vec<usize> = (0..self.panes()).map(|p| self.pane[p]).collect();
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for &i in &visible {
            for c in &self.tabs[i].cols {
                c.path.hash(&mut h);
            }
        }
        let sig = h.finish();
        if sig != self.watched_sig {
            self.watched_sig = sig;
            let mut w = self.mgr.watched.write();
            let before = std::mem::take(&mut *w);
            let mut back = Vec::new();
            for &i in &visible {
                for c in &self.tabs[i].cols {
                    let l = c.path.to_lowercase();
                    // Mientras no estaba a la vista nadie avisaba de sus cambios (otra pestaña,
                    // el historial): lo guardado puede ser viejo, así que se vuelve a leer.
                    if !before.contains(&l) {
                        back.push(c.path.clone());
                    }
                    w.insert(l);
                }
            }
            drop(w);
            // Lo que el índice no vigila (red, NAS, USB FAT/exFAT) se vigila carpeta por carpeta.
            let own: Vec<String> = visible.iter().flat_map(|&i| self.tabs[i].cols.iter().map(|c| c.path.clone())).filter(|p| crate::index::dirwatch::needs_own_watch(&self.mgr, p)).collect();
            crate::index::dirwatch::sync(&self.mgr, &own);
            for p in back {
                if self.dirs.state(&p).is_some_and(|s| s.raw.is_some()) {
                    self.dirs.reload(&p);
                }
            }
        }
    }

    // ------------------------------------------------------------ teclado

    fn keys(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        // Arrastrando una pestaña, Esc la devuelve a su lugar. Va antes que todo: `keys` corre antes
        // de dibujar y otros manejadores también usan Esc.
        if chrome::tab_drag_active(ctx) && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            chrome::tab_drag_cancel(ctx);
        }
        // Con un menú abierto, las teclas son del menú (Esc lo cierra).
        if self.palette.open || self.batch.is_some() || self.pattern.is_some() || self.hash.is_some() || self.locks.is_some() || self.default_dlg.is_some() || self.lang_dlg.is_some() || self.admin.is_some() || self.confirm_delete.is_some() || self.toolbar_dlg || self.conn_form.is_some() || self.first_run || egui::Popup::is_any_open(ctx) || chrome::overlay_open(ctx) {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Backtick)) {
            actions.push(Action::ToggleTerminal);
        }
        if self.term_focus && self.terminal.is_some() {
            return;
        }
        self.user_shortcuts(ctx, actions);
        let typing = ctx.egui_wants_keyboard_input() || self.rename.is_some();
        let consume = |m: Modifiers, k: Key| ctx.input_mut(|i| i.consume_key(m, k));
        let ctrl = Modifiers::CTRL;
        let cs = Modifiers::CTRL | Modifiers::SHIFT;

        // Atajos que funcionan siempre.
        if consume(ctrl, Key::T) {
            actions.push(Action::NewTab(None));
        }
        if consume(ctrl, Key::W) {
            actions.push(Action::CloseTab(self.cur));
        }
        // Ctrl+Mayús+RePág / AvPág mueven la pestaña activa un lugar (como en los navegadores).
        // Si algún día se agrega Ctrl+RePág, este va antes: un patrón Ctrl también acepta Ctrl+Mayús.
        if consume(cs, Key::PageUp) {
            actions.push(Action::MoveTabStep(-1));
        }
        if consume(cs, Key::PageDown) {
            actions.push(Action::MoveTabStep(1));
        }
        // Ctrl+Tab recorre las pestañas del panel enfocado (en el orden en que se ven).
        let mine = self.tabs_of(self.focus);
        let k = mine.iter().position(|&i| i == self.cur).unwrap_or(0);
        if consume(cs, Key::Tab) {
            actions.push(Action::SwitchTab(mine[(k + mine.len() - 1) % mine.len()]));
        } else if consume(ctrl, Key::Tab) {
            actions.push(Action::SwitchTab(mine[(k + 1) % mine.len()]));
        }
        if consume(ctrl, Key::Q) {
            crate::instance::request_quit();
        }
        if consume(cs, Key::Backslash) {
            actions.push(Action::ToggleQuad);
        }
        if consume(ctrl, Key::Backslash) {
            actions.push(Action::ToggleSplit);
        }
        // Tab (sin escribir en ningún campo) pasa al panel siguiente.
        if self.cfg.split && !ctx.egui_wants_keyboard_input() && self.rename.is_none() && consume(Modifiers::NONE, Key::Tab) {
            let next = (self.focus + 1) % self.panes();
            self.set_focus(next);
        }
        if consume(ctrl, Key::F) {
            self.tab().search.focus = true;
        }
        // Paleta de comandos.
        if consume(ctrl, Key::K) || consume(cs, Key::P) {
            actions.push(Action::OpenPalette);
        }
        if !typing && self.tabs[self.cur].tool.is_none() {
            if consume(cs, Key::S) {
                let t = self.target();
                actions.push(Action::Command("select_pattern", t));
            }
            if consume(ctrl, Key::I) {
                let t = self.target();
                actions.push(Action::Command("invert_selection", t));
            }
        }
        if consume(cs, Key::L) {
            actions.push(Action::ToggleFlat);
        }
        if consume(cs, Key::R) {
            let t = self.target();
            actions.push(Action::Command("batch_rename", t));
        }
        if consume(ctrl, Key::L) {
            let p = self.tab().path().to_string();
            self.tab().path_edit = Some(p);
        }
        if consume(ctrl, Key::Num1) {
            actions.push(Action::SetView(ViewMode::Columns));
        }
        if consume(ctrl, Key::Num2) {
            actions.push(Action::SetView(ViewMode::Details));
        }
        if consume(ctrl, Key::Num3) {
            actions.push(Action::SetView(ViewMode::Grid));
        }
        if consume(ctrl, Key::P) {
            actions.push(Action::TogglePreview);
        }
        if consume(ctrl, Key::H) {
            actions.push(Action::ToggleHidden);
        }
        if consume(Modifiers::NONE, Key::F5) {
            actions.push(Action::Refresh);
        }
        let (extra1, extra2) = ctx.input(|i| (i.pointer.button_pressed(egui::PointerButton::Extra1), i.pointer.button_pressed(egui::PointerButton::Extra2)));
        if extra1 {
            actions.push(Action::Back);
        }
        if extra2 {
            actions.push(Action::Forward);
        }
        if consume(Modifiers::ALT, Key::ArrowLeft) {
            actions.push(Action::Back);
        }
        if consume(Modifiers::ALT, Key::ArrowRight) {
            actions.push(Action::Forward);
        }
        if consume(Modifiers::ALT, Key::ArrowUp) {
            actions.push(Action::Up);
        }

        if !typing && consume(ctrl, Key::Z) {
            let t = self.target();
            actions.push(Action::Command("undo", t));
        }
        // Una pestaña con una herramienta no tiene lista de archivos.
        if self.tabs[self.cur].tool.is_some() {
            return;
        }
        let search_active = self.tabs[self.cur].search.active();
        if search_active {
            // Navegación de resultados (también con el foco en la caja de búsqueda).
            let n = self.tabs[self.cur].search.results.as_ref().map_or(0, |r| r.len());
            let sid = Id::new(("search", self.tabs[self.cur].id));
            let s = &mut self.tabs[self.cur].search;
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) && n > 0 {
                s.cursor = (s.cursor + 1).min(n - 1);
                s.scroll_to_cursor = true;
                // Soltar la caja de búsqueda para que Espacio abra la vista rápida.
                ctx.memory_mut(|m| m.surrender_focus(sid));
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                s.cursor = s.cursor.saturating_sub(1);
                s.scroll_to_cursor = true;
                ctx.memory_mut(|m| m.surrender_focus(sid));
            }
            let row = s.results.as_ref().and_then(|r| r.row(s.cursor));
            if let Some(row) = row {
                if consume(ctrl, Key::Enter) {
                    actions.push(Action::Reveal(row.path()));
                } else if consume(Modifiers::NONE, Key::Enter) {
                    actions.push(Action::Open { path: row.path(), is_dir: row.is_dir });
                }
            }
            if consume(Modifiers::NONE, Key::Escape) {
                if self.ql.open {
                    self.ql.close();
                } else {
                    let s = &mut self.tabs[self.cur].search;
                    s.text.clear();
                    ctx.memory_mut(|m| m.surrender_focus(Id::new(("search", self.tabs[self.cur].id))));
                }
            }
        }
        if typing {
            return;
        }
        // Con la Vista rápida abierta, ← → RePág AvPág F11 son primero de ella (otro archivo de
        // la selección, página del PDF, 5 s de audio o video, maximizar); si no los usa, siguen
        // siendo de la lista.
        if self.ql.open {
            let grid = !search_active && self.cfg.view == ViewMode::Grid;
            for k in [Key::ArrowLeft, Key::ArrowRight, Key::PageUp, Key::PageDown, Key::F11] {
                let pressed = ctx.input(|i| i.modifiers.is_none() && i.key_pressed(k));
                if pressed && self.ql.key(k, grid) {
                    consume(Modifiers::NONE, k);
                    ctx.request_repaint();
                }
            }
        }
        if search_active {
            if consume(Modifiers::NONE, Key::Space) {
                self.ql.toggle();
            }
            // Escribir con la lista enfocada sigue editando la búsqueda (la Vista rápida sigue
            // al resultado enfocado).
            let typed: String = ctx.input(|i| i.events.iter().filter_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None }).collect());
            let typed = typed.replace(' ', "");
            if !typed.is_empty() {
                let s = &mut self.tabs[self.cur].search;
                s.text.push_str(&typed);
                s.focus = true;
            }
            if consume(Modifiers::NONE, Key::Backspace) {
                let s = &mut self.tabs[self.cur].search;
                s.text.pop();
                s.focus = true;
            }
            return;
        }

        let columns = self.cfg.view == ViewMode::Columns;
        // Con un filtro a medio escribir, el espacio es una letra más.
        if self.tabs[self.cur].filter.is_empty() && consume(Modifiers::NONE, Key::Space) {
            self.ql.toggle();
        }
        if consume(Modifiers::NONE, Key::Escape) {
            if self.ql.open {
                self.ql.close();
            } else if !self.tab().filter.is_empty() {
                self.tab().filter.clear();
            } else if self.tab().flat && self.tabs[self.cur].active_col().selected().is_empty() {
                actions.push(Action::ToggleFlat);
            } else {
                self.tab().active_col_mut().multi.clear();
            }
        }
        // Mover el cursor (en la cuadrícula, ↑↓ saltan una fila y ←→ de a uno).
        let grid = self.cfg.view == ViewMode::Grid;
        let step = if grid { views::grid_columns(ctx, self.tabs[self.cur].id) as isize } else { 1 };
        let down = consume(Modifiers::NONE, Key::ArrowDown);
        let up = consume(Modifiers::NONE, Key::ArrowUp);
        let right = grid && consume(Modifiers::NONE, Key::ArrowRight);
        let left = grid && consume(Modifiers::NONE, Key::ArrowLeft);
        let home = consume(Modifiers::NONE, Key::Home);
        let end = consume(Modifiers::NONE, Key::End);
        let pgdn = consume(Modifiers::NONE, Key::PageDown);
        let pgup = consume(Modifiers::NONE, Key::PageUp);
        if down || up || left || right || home || end || pgdn || pgup {
            let cursor = self.tabs[self.cur].active_col().cursor.clone();
            let (ci, _, list) = self.active_list();
            if !list.is_empty() {
                let pos = cursor.and_then(|c| list.iter().position(|e| e.name == c));
                let n = list.len() as isize;
                let next = match pos {
                    None => 0,
                    Some(p) => {
                        let p = p as isize;
                        let d = if down {
                            step
                        } else if up {
                            -step
                        } else if right {
                            1
                        } else if left {
                            -1
                        } else if pgdn {
                            15 * step
                        } else if pgup {
                            -15 * step
                        } else if home {
                            -n
                        } else {
                            n
                        };
                        (p + d).clamp(0, n - 1)
                    }
                } as usize;
                let e = &list[next];
                actions.push(Action::Select { col: ci, name: e.name.clone(), is_dir: e.is_dir, ctrl: false, shift: false });
            }
        }
        if self.cfg.view == ViewMode::Details && !self.tabs[self.cur].flat {
            let right = consume(Modifiers::NONE, Key::ArrowRight);
            let left = consume(Modifiers::NONE, Key::ArrowLeft);
            if right || left {
                let path = self.tabs[self.cur].path().to_string();
                let cursor = self.tabs[self.cur].active_col().cursor.clone();
                if let Some(c) = cursor {
                    let is_dir = self.entry_in(&path, &c).is_some_and(|e| e.is_dir);
                    let open = self.tabs[self.cur].cols.last().is_some_and(|col| col.expanded.contains(&c.to_lowercase()));
                    if right && is_dir && !open {
                        actions.push(Action::ToggleExpand(c));
                    } else if left && open {
                        actions.push(Action::ToggleExpand(c));
                    } else if left {
                        // Fila de adentro: ir a la carpeta que la contiene (y plegarla).
                        if let Some((parent, _)) = c.rsplit_once('\\') {
                            let ci = self.tabs[self.cur].cols.len() - 1;
                            actions.push(Action::Select { col: ci, name: parent.to_string(), is_dir: true, ctrl: false, shift: false });
                        }
                    }
                }
            }
        }
        if columns {
            if consume(Modifiers::NONE, Key::ArrowRight) {
                let tab = self.tab();
                let ci = tab.active.min(tab.cols.len() - 1);
                if ci + 1 < tab.cols.len() {
                    let next_path = tab.cols[ci + 1].path.clone();
                    let list = self.view_of(&next_path);
                    if let Some(first) = list.first() {
                        actions.push(Action::Select { col: ci + 1, name: first.name.clone(), is_dir: first.is_dir, ctrl: false, shift: false });
                    }
                }
            }
            if consume(Modifiers::NONE, Key::ArrowLeft) {
                let tab = self.tab();
                let ci = tab.active.min(tab.cols.len() - 1);
                if ci > 0 {
                    tab.cols.truncate(ci + 1);
                    tab.cols[ci].cursor = None;
                    tab.cols[ci].multi.clear();
                    tab.active = ci - 1;
                }
            }
        }
        if consume(Modifiers::NONE, Key::Enter) {
            if let Some((dir, name)) = self.tabs[self.cur].focused() {
                if let Some(e) = self.entry_in(&dir, &name) {
                    actions.push(Action::Open { path: fsx::join(&dir, &name), is_dir: e.is_dir });
                }
            }
        }
        if consume(Modifiers::ALT, Key::Enter) {
            let p = self.tabs[self.cur].selected_paths().first().cloned().unwrap_or_else(|| self.tabs[self.cur].path().to_string());
            actions.push(Action::Properties(p));
        }
        if consume(Modifiers::NONE, Key::Backspace) {
            // Con filtro, Retroceso lo edita; sin filtro, sube una carpeta.
            if self.tab().filter.is_empty() {
                actions.push(Action::Up);
            } else {
                self.tab().filter.pop();
            }
        }
        if consume(Modifiers::NONE, Key::F2) {
            if let Some((dir, name)) = self.tabs[self.cur].focused() {
                actions.push(Action::StartRename(dir, name));
            }
        }
        if consume(Modifiers::NONE, Key::Delete) {
            let sel = self.tabs[self.cur].selected_paths();
            if !sel.is_empty() {
                actions.push(Action::Delete(sel, false));
            }
        }
        if consume(cs, Key::N) {
            let p = self.tabs[self.cur].active_col().path.clone();
            actions.push(Action::NewFolder(p));
        }
        if consume(cs, Key::C) {
            let sel = self.tabs[self.cur].selected_paths();
            if !sel.is_empty() {
                actions.push(Action::CopyPath(sel));
            }
        }
        if consume(Modifiers::SHIFT, Key::F10) {
            let sel = self.tabs[self.cur].selected_paths();
            if !sel.is_empty() {
                actions.push(Action::NativeMenu(sel));
            }
        }
        if consume(ctrl, Key::A) {
            // Igual que el comando "select_all": solo lo que deja ver el filtro escrito.
            let (_, _, list) = self.active_list();
            let col = self.tab().active_col_mut();
            col.multi = list.iter().map(|e| e.name.clone()).collect();
        }
        // Copiar / cortar llegan como eventos; Mayús+Supr llega como "cortar".
        let (copy, cut, shift) = ctx.input(|i| {
            (i.events.iter().any(|e| matches!(e, egui::Event::Copy)), i.events.iter().any(|e| matches!(e, egui::Event::Cut)), i.modifiers.shift && !i.modifiers.ctrl)
        });
        let sel = self.tabs[self.cur].selected_paths();
        if cut && shift {
            if !sel.is_empty() {
                actions.push(Action::Delete(sel.clone(), true));
            }
        } else if (copy || cut) && !sel.is_empty() {
            actions.push(Action::Copy(sel.clone(), cut));
        }
        // Ctrl+V con archivos en el portapapeles no genera evento: se lee el teclado.
        let v_down = unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
            (GetAsyncKeyState(0x56) as u16 & 0x8000 != 0) && (GetAsyncKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000 != 0)
        };
        if v_down && !self.paste_latch && ctx.input(|i| i.focused) {
            let p = self.tabs[self.cur].active_col().path.clone();
            actions.push(Action::Paste(p));
        }
        self.paste_latch = v_down;

        // Escribir filtra la carpeta enfocada (sin distinguir mayúsculas ni acentos).
        let typed: String = ctx.input(|i| {
            if i.modifiers.ctrl || i.modifiers.alt {
                return String::new();
            }
            i.events
                .iter()
                .filter_map(|e| if let egui::Event::Text(t) = e { Some(t.clone()) } else { None })
                .collect()
        });
        // El espacio abre la vista rápida; solo cuenta dentro de un filtro ya empezado.
        let typed = if self.tabs[self.cur].filter.is_empty() { typed.trim_start().to_string() } else { typed };
        if !typed.is_empty() {
            // La Vista rápida no se cierra: sigue al primer resultado.
            self.tab().filter.push_str(&typed);
        }
        // Si lo enfocado quedó fuera del filtro, enfocar el primer resultado.
        if !self.tabs[self.cur].filter.is_empty() {
            let cursor = self.tabs[self.cur].active_col().cursor.clone();
            let (ci, _, list) = self.active_list();
            if !cursor.is_some_and(|c| list.iter().any(|e| e.name == c)) {
                if let Some(e) = list.first() {
                    actions.push(Action::Select { col: ci, name: e.name.clone(), is_dir: e.is_dir, ctrl: false, shift: false });
                }
            }
        }
    }

    // ------------------------------------------------------------ acciones

    fn apply(&mut self, ctx: &egui::Context, a: Action) {
        let columns = self.cfg.view == ViewMode::Columns;
        // La papelera es un lugar más: navegar desde ella la reemplaza en la misma pestaña,
        // y Atrás / Subir vuelven a la carpeta desde donde se abrió.
        if matches!(self.tabs[self.cur].tool.as_deref(), Some(super::tools::Tool::Recycle(_))) {
            match &a {
                Action::Back | Action::Up => {
                    self.tabs[self.cur].tool = None;
                    return;
                }
                Action::Forward | Action::Select { .. } => return,
                Action::Navigate(_) | Action::Reveal(_) | Action::Open { is_dir: true, .. } => self.tabs[self.cur].tool = None,
                // Un comprimido se abre como carpeta.
                Action::Open { path, .. } if fsx::archive::is_dir(path) => self.tabs[self.cur].tool = None,
                _ => {}
            }
        }
        // Navegar desde otra herramienta (duplicados, comparar) no la pisa: abre una pestaña nueva.
        if self.tabs[self.cur].tool.is_some() {
            match &a {
                Action::Back | Action::Forward | Action::Up | Action::Select { .. } => return,
                Action::Navigate(_) | Action::Reveal(_) | Action::Open { is_dir: true, .. } => {
                    let path = self.tabs[self.cur].path().to_string();
                    self.apply(ctx, Action::NewTab(Some(path)));
                }
                Action::Open { path, .. } if fsx::archive::is_dir(path) => {
                    let path = self.tabs[self.cur].path().to_string();
                    self.apply(ctx, Action::NewTab(Some(path)));
                }
                _ => {}
            }
        }
        match a {
            Action::Navigate(p) => {
                let p = fsx::normalize(&p);
                // Sin preguntarle al disco en el hilo de la interfaz: un disco mecánico dormido
                // tarda segundos en contestar y la ventana quedaba congelada. Una unidad es una
                // carpeta; lo demás se pregunta con un plazo, y si no contesta a tiempo se entra
                // igual (el listado dirá si no existe).
                let root = p.len() <= 3 && p.as_bytes().get(1) == Some(&b':');
                if root || fsx::probe_dir_like(&p, 40).unwrap_or(true) {
                    let tab = self.tab();
                    tab.search.text.clear();
                    tab.navigate(&p, true);
                } else if fsx::exists_like(&p) {
                    self.tab().reveal(&p);
                } else {
                    self.toast_err(ctx, tf!("app.no_existe", ruta = p));
                }
            }
            Action::PathInput(text) => {
                let raw = text.trim().to_string();
                if raw.is_empty() {
                    return;
                }
                if raw == ".." {
                    return self.apply(ctx, Action::Up);
                }
                let dir = self.tabs[self.cur].path().to_string();
                let p = fsx::expand_user_path(&raw);
                let absolute = p.as_bytes().get(1) == Some(&b':') || p.starts_with("\\\\");
                let rel = (!dir.is_empty()).then(|| fsx::join(&dir, &p));
                if absolute {
                    self.apply(ctx, Action::Navigate(p));
                } else if let Some(rel) = rel.filter(|r| fsx::exists_like(r)) {
                    // Una carpeta (o archivo) de la carpeta actual.
                    self.apply(ctx, Action::Navigate(rel));
                } else if p.contains(['\\', '/']) && !raw.contains("://") {
                    self.toast_err(ctx, tf!("app.no_existe", ruta = p));
                } else {
                    // Un programa: como en «Ejecutar», abierto en esta carpeta.
                    match shell::run_typed(&raw, &dir) {
                        Some(what) => self.toast(ctx, tf!("app.abriendo_esta_carpeta", que = what)),
                        None => self.toast_err(ctx, tf!("app.no_carpeta_ni_programa", texto = raw)),
                    }
                }
            }
            Action::OpenMenu(req) => {
                let (paths, background) = req.shell_key();
                if let Some(s) = &self.shell_menus {
                    // Con Mayús, también las opciones "extendidas" de Windows. Si ya se leyó por
                    // adelantado (la selección estaba quieta), se usa ese: abre completo al instante.
                    let shift = ctx.input(|i| i.modifiers.shift);
                    if shift || s.get(&paths, background).is_none() {
                        s.build(paths, background, shift);
                    }
                }
                self.menu = Some(MenuWin { req, anchor: shell::cursor_pos(), opened: ctx.input(|i| i.time), query: String::new(), show_hidden: false, subs: Vec::new(), styled: 0 });
            }
            Action::ShellInvoke(token, id) => {
                if let Some(s) = &self.shell_menus {
                    s.invoke(token, id);
                }
            }
            Action::TogglePin(key) => {
                if key.is_empty() {
                    return;
                }
                if let Some(i) = self.cfg.menu_pins.iter().position(|k| *k == key) {
                    self.cfg.menu_pins.remove(i);
                } else {
                    self.cfg.menu_pins.push(key);
                }
                self.save_cfg();
            }
            Action::ForgetSearch(k) => {
                match k {
                    Some(k) if k < self.cfg.search_history.len() => {
                        self.cfg.search_history.remove(k);
                    }
                    Some(_) => {}
                    None => self.cfg.search_history.clear(),
                }
                self.save_cfg();
            }
            Action::NewTab(p) => {
                let path = p.unwrap_or_else(|| self.tabs[self.cur].path().to_string());
                let id = self.next_id;
                self.next_id += 1;
                let mut t = Tab::new(id, &path);
                t.pane = self.focus as u8;
                let at = self.cur + 1;
                self.tabs.insert(at, t);
                for q in 0..4 {
                    if self.pane[q] >= at {
                        self.pane[q] += 1;
                    }
                }
                self.pane[self.focus] = at;
                self.cur = at;
                self.normalize_tab_order();
            }
            Action::CloseTab(i) => {
                // Cada panel conserva al menos una pestaña.
                if i < self.tabs.len() {
                    let p = self.tabs[i].pane as usize;
                    let mine = self.tabs_of(p);
                    if mine.len() > 1 {
                        let k = mine.iter().position(|&x| x == i).unwrap_or(0);
                        let next = if k > 0 { mine[k - 1] } else { mine[1] };
                        self.tabs.remove(i);
                        for q in 0..4 {
                            if self.pane[q] == i {
                                self.pane[q] = if next > i { next - 1 } else { next };
                            } else if self.pane[q] > i {
                                self.pane[q] -= 1;
                            }
                        }
                        self.cur = self.pane[self.focus];
                    }
                }
            }
            Action::NewTabGroup(i) if i < self.tabs.len() => {
                let id = self.cfg.tab_groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                let color = self.cfg.tab_groups.len() % crate::fsx::tags::COLORS.len();
                self.cfg.tab_groups.push(super::config::TabGroup { id, name: tf!("barra.grupo_n", n = id), color, collapsed: false });
                self.tabs[i].group = id;
                // Recién creado: listo para escribirle el nombre (en su panel).
                chrome::start_group_rename(ctx, id, &tf!("barra.grupo_n", n = id), self.tabs[i].pane as usize);
                pulse_group(ctx, id);
                self.normalize_tab_order();
                self.save_cfg();
            }
            Action::SetTabGroup(i, g) if i < self.tabs.len() => {
                self.tabs[i].group = g;
                if g != 0 {
                    pulse_group(ctx, g);
                }
                self.normalize_tab_order();
                self.save_cfg();
            }
            Action::NewTabGroup(_) | Action::SetTabGroup(..) => {}
            Action::MoveTab { id, pane, before, group } => self.move_tab(ctx, id, pane, before, group),
            Action::MoveTabStep(dir) => {
                let mine = self.tabs_of(self.focus);
                let valid = |g: u64| if self.cfg.tab_groups.iter().any(|x| x.id == g) { g } else { 0 };
                let order: Vec<(u64, u64)> = mine.iter().map(|&i| (self.tabs[i].id, valid(self.tabs[i].group))).collect();
                let collapsed: Vec<u64> = self.cfg.tab_groups.iter().filter(|g| g.collapsed).map(|g| g.id).collect();
                let id = self.tabs[self.cur].id;
                if let Some((before, group)) = chrome::tab_step(&order, &collapsed, id, dir) {
                    self.move_tab(ctx, id, self.focus, before, group);
                }
            }
            Action::MoveTabOther => {
                if let Some(o) = self.other_pane() {
                    let id = self.tabs[self.cur].id;
                    self.move_tab(ctx, id, o, None, 0);
                }
            }
            Action::ToggleTabGroup(g) => {
                if let Some(x) = self.cfg.tab_groups.iter_mut().find(|x| x.id == g) {
                    x.collapsed ^= true;
                    pulse_group(ctx, g);
                }
                self.save_cfg();
            }
            Action::RenameTabGroup(g, name) => {
                if let Some(x) = self.cfg.tab_groups.iter_mut().find(|x| x.id == g) {
                    if !name.trim().is_empty() {
                        x.name = name.trim().to_string();
                    }
                }
                self.save_cfg();
            }
            Action::RecolorTabGroup(g, c) => {
                if let Some(x) = self.cfg.tab_groups.iter_mut().find(|x| x.id == g) {
                    x.color = c;
                }
                self.save_cfg();
            }
            Action::Ungroup(g) => {
                for t in self.tabs.iter_mut().filter(|t| t.group == g) {
                    t.group = 0;
                }
                self.normalize_tab_order();
                self.save_cfg();
            }
            Action::CloseTabGroup(g) => {
                let mut idx: Vec<usize> = (0..self.tabs.len()).filter(|&i| self.tabs[i].group == g).collect();
                idx.reverse();
                for i in idx {
                    self.apply(ctx, Action::CloseTab(i));
                }
                for t in self.tabs.iter_mut().filter(|t| t.group == g) {
                    t.group = 0;
                }
                self.save_cfg();
            }
            Action::SwitchTab(i) => {
                if i < self.tabs.len() {
                    let p = self.tabs[i].pane as usize;
                    self.pane[p] = i;
                    self.set_focus(p);
                }
            }
            Action::ToggleSplit => {
                self.cfg.split ^= true;
                if !self.cfg.split {
                    self.cfg.quad = false;
                    self.set_focus(0);
                } else if self.tabs[self.pane[1]].pane != 1 {
                    // Primera vez: el panel derecho empieza en la misma carpeta.
                    self.ensure_pane(1);
                    self.set_focus(1);
                }
                self.save_cfg();
            }
            Action::ToggleTerminal => {
                if self.terminal.is_some() {
                    self.terminal = None;
                    self.term_focus = false;
                } else {
                    let dir = self.tabs[self.cur].active_col().path.clone();
                    let dir = if self.tabs[self.cur].tool.is_some() || dir.is_empty() || fsx::archive::split(&dir).is_some() { self.places.first().map(|p| p.path.clone()).unwrap_or_default() } else { dir };
                    match super::terminal::Terminal::spawn(&dir, ctx) {
                        Ok(term) => {
                            self.terminal = Some(term);
                            self.term_focus = true;
                        }
                        Err(e) => self.toast_err(ctx, tf!("app.no_pudo", error = e)),
                    }
                }
            }
            Action::ToggleQuad => {
                if self.cfg.quad {
                    self.cfg.quad = false;
                    let f = self.focus.min(1);
                    self.set_focus(f);
                } else {
                    self.cfg.split = true;
                    self.cfg.quad = true;
                    for p in 1..4 {
                        self.ensure_pane(p);
                    }
                }
                self.save_cfg();
            }
            Action::SendToOther { paths, mv } => match self.other_path() {
                Some(dest) => self.transfer(ctx, paths, dest, mv),
                None => self.toast(ctx, t!("app.abre_vista_dividida_ctrl_enviar")),
            },
            Action::DropFiles { paths, dest, force } => {
                if self.read_only(ctx, &dest) {
                    return;
                }
                // Como en el Explorador: mismo disco = mover; otro disco = copiar.
                // Ctrl fuerza copiar y Mayús fuerza mover.
                let same_drive = paths.first().is_some_and(|p| fsx::transfer::same_volume(p, &dest));
                let mv = force.unwrap_or(same_drive);
                self.transfer(ctx, paths, dest, mv);
            }
            Action::TransferPause(id, p) => self.xfer.set_paused(id, p),
            Action::TransferCancel(id) => self.xfer.cancel(id),
            Action::TransferResolve(id, c, all) => self.xfer.resolve(id, c, all),
            Action::OpenPalette => self.palette.show(),
            Action::ToggleExpand(rel) => {
                let col = self.tab().cols.last_mut().unwrap();
                let k = rel.to_lowercase();
                if !col.expanded.remove(&k) {
                    col.expanded.insert(k);
                } else {
                    // Al plegar, también lo de adentro.
                    let inside = format!("{k}\\");
                    col.expanded.retain(|x| !x.starts_with(&inside));
                }
            }
            Action::SetProperty(path, name, value) => {
                let (result, mgr) = (self.service_result.clone(), self.mgr.clone());
                std::thread::spawn(move || {
                    fsx::shell::com_init();
                    if let Err(e) = fsx::props::set(&path, name, &value) {
                        *result.lock() = Some(tf!("app.no_pudo", error = e));
                    }
                    mgr.wake_ui();
                });
            }
            Action::ToggleColumn(id) => {
                if let Some(i) = self.cfg.extra_columns.iter().position(|x| *x == id) {
                    self.cfg.extra_columns.remove(i);
                } else {
                    self.cfg.extra_columns.push(id);
                }
                views::set_extra_columns(&self.cfg.extra_columns);
                self.save_cfg();
            }
            Action::RunCommand(id) => {
                if let Some(c) = super::commands::ALL.iter().find(|c| c.id == id) {
                    let t = self.target();
                    if super::commands::available(c, &t) {
                        self.apply(ctx, Action::Command(c.id, t));
                    }
                }
            }
            Action::CustomizeToolbar => self.toolbar_dlg = true,
            Action::SaveWorkspace(name) => {
                self.save_cfg();
                let w = super::config::Workspace {
                    name: name.clone(),
                    tabs: self.cfg.tabs.clone(),
                    active_tab: self.cfg.active_tab,
                    tabs_right: self.cfg.tabs_right.clone(),
                    active_right: self.cfg.active_right,
                    split: self.cfg.split,
                };
                self.cfg.workspaces.retain(|x| !x.name.eq_ignore_ascii_case(&name));
                self.cfg.workspaces.push(w);
                self.save_cfg();
                self.toast(ctx, tf!("app.espacio_guardado", nombre = name));
            }
            Action::OpenWorkspace(name) => {
                if let Some(w) = self.cfg.workspaces.iter().find(|w| w.name == name).cloned() {
                    self.open_workspace(&w);
                    self.toast(ctx, tf!("app.espacio_abierto", nombre = name));
                }
            }
            Action::DeleteWorkspace(name) => {
                self.cfg.workspaces.retain(|w| w.name != name);
                self.save_cfg();
                self.toast(ctx, tf!("app.espacio_borrado", nombre = name));
            }
            Action::SetAlias(alias, dir) => {
                self.cfg.aliases.retain(|(a, _)| !a.eq_ignore_ascii_case(&alias));
                self.cfg.aliases.push((alias.clone(), dir.clone()));
                self.save_cfg();
                self.toast(ctx, tf!("app.alias_guardado", alias = alias, carpeta = fsx::file_name(&dir)));
            }
            Action::SetShortcut(keys, id) => {
                // Un atajo es de un solo comando: si ya era de otro, pasa a este.
                self.cfg.shortcuts.retain(|(k, c)| *c != id && *k != keys);
                self.cfg.shortcuts.push((keys.clone(), id.clone()));
                self.save_cfg();
                let label = super::commands::get(super::commands::ALL.iter().find(|c| c.id == id).map_or("open", |c| c.id)).label();
                self.toast(ctx, tf!("app.atajo_guardado", teclas = super::commands::keys_label(&keys), comando = label));
            }
            Action::ToggleFlat => {
                let on = !self.tabs[self.cur].flat;
                let tab = self.tab();
                tab.flat = on;
                // Que `resolve_views` vuelva a elegir la vista: en plano, Columnas pasa a Detalles sin
                // dejarlo recordado para la carpeta (al apagarlo, vuelve la vista de siempre).
                tab.view = None;
                tab.filter.clear();
                let c = tab.active_col_mut();
                c.cursor = None;
                c.multi.clear();
                if on {
                    let key = format!("{}{}", fsx::FLAT_KEY, self.tabs[self.cur].path());
                    self.dirs.reload(&key);
                }
            }
            Action::OpenOther(path) => {
                if !self.cfg.split {
                    self.apply(ctx, Action::ToggleSplit);
                }
                let other = self.other_pane().unwrap_or(1);
                let ti = self.pane[other];
                if self.tabs[ti].tool.is_some() {
                    self.set_focus(other);
                    self.apply(ctx, Action::NewTab(Some(path)));
                } else {
                    self.tabs[ti].search.text.clear();
                    self.tabs[ti].navigate(&path, true);
                }
            }
            Action::OpenRecycle => {
                let Some(h) = self.hwnd else { return };
                if matches!(self.tabs[self.cur].tool.as_deref(), Some(super::tools::Tool::Recycle(_))) {
                    return;
                }
                let tool = super::tools::Tool::Recycle(super::tools::RecycleTool::new(h, self.mgr.clone(), ctx));
                if self.tabs[self.cur].tool.is_none() {
                    // En la misma pestaña, como cualquier lugar.
                    let tab = self.tab();
                    tab.search.text.clear();
                    tab.filter.clear();
                    tab.tool = Some(Box::new(tool));
                } else {
                    let dir = self.tabs[self.cur].path().to_string();
                    self.open_tool(ctx, dir, tool);
                }
            }
            Action::EditConnection(i) => {
                let c = i.and_then(|i| self.cfg.connections.get(i).cloned()).unwrap_or(fsx::remote::Connection { secure: true, ..Default::default() });
                self.conn_form = Some((i, c, String::new(), true, String::new()));
            }
            Action::DeleteConnection(i) if i < self.cfg.connections.len() => {
                let c = self.cfg.connections.remove(i);
                fsx::remote::forget_password(&c);
                self.save_cfg();
            }
            Action::ForgetPassword(i) => {
                if let Some(c) = self.cfg.connections.get(i) {
                    fsx::remote::forget_password(c);
                    self.toast(ctx, t!("app.contrasena_olvidada"));
                }
            }
            Action::Connect(i) => {
                if let Some(c) = self.cfg.connections.get(i).cloned() {
                    self.connect(ctx, i, c, None, false);
                }
            }
            Action::DeleteConnection(_) => {}
            Action::OpenCollection(name) => {
                if self.tabs[self.cur].tool.is_some() {
                    let home = self.places.first().map(|p| p.path.clone()).unwrap_or_else(|| "C:\\".into());
                    self.apply(ctx, Action::NewTab(Some(home)));
                }
                let s = &mut self.tabs[self.cur].search;
                s.text = fsx::collections::query_for(&name);
                s.here = false;
                s.sort = crate::index::ResultSort::Name;
                s.desc = false;
            }
            Action::AddToCollection(name, paths) => {
                let n = paths.len();
                fsx::collections::add(&name, &paths);
                self.toast(ctx, tp!(n, "app.agregado_coleccion", nombre = name));
                self.refresh_collection_tab();
            }
            Action::RemoveFromCollection(name, paths) => {
                fsx::collections::remove(&name, &paths);
                self.refresh_collection_tab();
            }
            Action::NewCollection(paths) => self.palette.ask_collection(paths),
            Action::DeleteCollection(name) => {
                fsx::collections::delete(&name);
                self.toast(ctx, tf!("app.coleccion_borrada", nombre = name));
            }
            Action::ShelfAdd(paths) => {
                for p in paths {
                    if !self.shelf.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                        self.shelf.push(p);
                    }
                }
            }
            Action::ShelfRemove(p) => self.shelf.retain(|x| *x != p),
            Action::ShelfClear => self.shelf.clear(),
            Action::ShelfToHere(mv) => {
                let dest = self.tabs[self.cur].active_col().path.clone();
                if !self.shelf.is_empty() && self.tabs[self.cur].tool.is_none() && !self.read_only(ctx, &dest) {
                    let paths = std::mem::take(&mut self.shelf);
                    self.transfer(ctx, paths, dest, mv);
                }
            }
            Action::OpenTag(color) => {
                if matches!(self.tabs[self.cur].tool.as_deref(), Some(super::tools::Tool::Recycle(_))) {
                    self.tabs[self.cur].tool = None;
                }
                if self.tabs[self.cur].tool.is_some() {
                    let home = self.places.first().map(|p| p.path.clone()).unwrap_or_else(|| "C:\\".into());
                    self.apply(ctx, Action::NewTab(Some(home)));
                }
                let s = &mut self.tabs[self.cur].search;
                s.text = fsx::tags::query_for(color);
                s.here = false;
                s.sort = crate::index::ResultSort::Name;
                s.desc = false;
            }
            Action::ToggleTag(paths, color) => {
                fsx::tags::toggle(&paths, color);
                self.refresh_tag_search();
            }
            Action::ClearTags(paths) => {
                fsx::tags::clear(&paths);
                self.refresh_tag_search();
            }
            Action::OpenRecent => {
                // En la misma pestaña (si es una carpeta o la papelera); Esc o cualquier lugar vuelven a ella.
                if matches!(self.tabs[self.cur].tool.as_deref(), Some(super::tools::Tool::Recycle(_))) {
                    self.tabs[self.cur].tool = None;
                }
                if self.tabs[self.cur].tool.is_some() {
                    let home = self.places.first().map(|p| p.path.clone()).unwrap_or_else(|| "C:\\".into());
                    self.apply(ctx, Action::NewTab(Some(home)));
                }
                let s = &mut self.tabs[self.cur].search;
                s.text = "recientes:".into();
                s.here = false;
                s.sort = crate::index::ResultSort::Modified;
                s.desc = true;
            }
            Action::Command(id, t) => self.run_command(ctx, id, t),
            Action::TransferClear => {
                self.xfer.clear_finished();
                self.show_transfers = false;
            }
            Action::Reveal(p) => {
                let tab = self.tab();
                tab.search.text.clear();
                tab.reveal(&p);
                // Un listado nuevo: el archivo puede ser recién creado (una descarga que se acaba
                // de "mostrar en carpeta") y no estar todavía en el que había.
                if let Some(parent) = fsx::parent_of(&p) {
                    self.dirs.reload(&parent);
                }
            }
            Action::Select { col, name, is_dir, ctrl, shift } => {
                self.rename = None;
                let path = self.tabs[self.cur].cols.get(col).map(|c| c.path.clone());
                let Some(path) = path else { return };
                if ctrl || shift {
                    let list = self.view_of(&path);
                    let tab = self.tab();
                    tab.cols.truncate(col + 1);
                    tab.active = col;
                    let c = &mut tab.cols[col];
                    if ctrl {
                        if c.multi.is_empty() {
                            if let Some(cur) = c.cursor.clone() {
                                c.multi.insert(cur);
                            }
                        }
                        if !c.multi.remove(&name) {
                            c.multi.insert(name.clone());
                        }
                        c.anchor = Some(name.clone());
                    } else {
                        let anchor = c.anchor.clone().or(c.cursor.clone()).unwrap_or(name.clone());
                        let a = list.iter().position(|e| e.name == anchor).unwrap_or(0);
                        let b = list.iter().position(|e| e.name == name).unwrap_or(0);
                        let (lo, hi) = (a.min(b), a.max(b));
                        c.multi = list[lo..=hi].iter().map(|e| e.name.clone()).collect();
                    }
                    c.cursor = Some(name);
                } else {
                    self.tab().select(col, &name, is_dir, columns);
                }
            }
            Action::SetSelection { col, names } => {
                self.rename = None;
                let cursor = names.first().cloned().filter(|n| self.cursor_ok(col, n));
                let tab = self.tab();
                if col < tab.cols.len() {
                    tab.cols.truncate(col + 1);
                    tab.active = col;
                    let c = &mut tab.cols[col];
                    c.cursor = cursor;
                    c.anchor = names.first().cloned();
                    c.multi = names.into_iter().collect();
                }
            }
            Action::DragSelect { col, name } => {
                let cursor_ok = self.cursor_ok(col, &name);
                let tab = self.tab();
                if col < tab.cols.len() {
                    tab.active = col;
                    let c = &mut tab.cols[col];
                    if cursor_ok {
                        c.cursor = Some(name.clone());
                    }
                    c.multi = [name.clone()].into_iter().collect();
                    c.anchor = Some(name);
                }
            }
            Action::Open { path, is_dir } => {
                // Abrir un archivo cierra la Vista rápida; entrar en una carpeta, no.
                if !is_dir && !fsx::archive::is_dir(&path) {
                    self.ql.close();
                }
                // Un comprimido (o una carpeta de adentro) se abre como carpeta.
                if is_dir || fsx::archive::is_dir(&path) {
                    let tab = self.tab();
                    tab.search.text.clear();
                    tab.navigate(&path, true);
                } else if fsx::archive::is_inside(&path) {
                    // Un archivo de adentro: se abre una copia temporal (los cambios no vuelven al comprimido).
                    self.toast(ctx, t!("app.abriendo_copia_temporal"));
                    let result = self.service_result.clone();
                    std::thread::spawn(move || match fsx::archive::materialize(&path) {
                        Some(tmp) if shell::open(&tmp) => {}
                        _ => *result.lock() = Some(t!("app.no_pudo_abrir_archivo").into()),
                    });
                } else if !shell::open(&path) {
                    self.toast_err(ctx, t!("app.no_pudo_abrir_archivo"));
                }
            }
            Action::OpenWith(p) => {
                shell::open_with(&p);
            }
            Action::QuickLook => {
                if !self.ql.open {
                    self.ql.toggle();
                }
            }
            Action::StartRename(dir, _) if self.read_only(ctx, &dir) => {}
            Action::Delete(paths, _) if paths.first().is_some_and(|p| fsx::archive::is_inside(p)) => {
                self.toast(ctx, t!("app.comprimidos_son_solo_lectura_extrae"));
            }
            Action::NewFolder(dir) if self.read_only(ctx, &dir) => {}
            Action::NewFile(dir, k) => {
                let Some(item) = fsx::shellnew::items().and_then(|i| i.get(k)) else { return };
                match fsx::shellnew::create(&dir, item) {
                    Ok(p) => {
                        self.push_undo(Undo::Copied(vec![p.clone()]));
                        self.dirs.reload(&dir);
                        let name = fsx::file_name(&p);
                        let tab = self.tab();
                        if let Some(ci) = tab.cols.iter().position(|c| c.path == dir) {
                            tab.cols.truncate(ci + 1);
                            tab.cols[ci].cursor = Some(name.clone());
                            tab.cols[ci].multi.clear();
                            tab.cols[ci].scroll_to_cursor = true;
                            tab.active = ci;
                        }
                        // Como en el Explorador: queda listo para escribirle el nombre.
                        self.rename = Some(Rename { dir, old: name.clone(), buf: name, first_frame: true });
                    }
                    Err(e) => self.toast_err(ctx, tf!("app.no_pudo_crear_archivo", error = e)),
                }
            }
            Action::Paste(dest) if self.read_only(ctx, &dest) => {}
            Action::StartRename(dir, name) => {
                // En la vista plana el nombre trae su subcarpeta: se edita solo el nombre.
                let buf = fsx::file_name(&name);
                self.rename = Some(Rename { dir, old: name, buf, first_frame: true });
            }
            Action::CommitRename => {
                if let Some(r) = self.rename.take() {
                    let new = r.buf.trim().to_string();
                    if !new.is_empty() && new != r.old {
                        let old_path = fsx::join(&r.dir, &r.old);
                        // En vista plana o de árbol, `old` es "sub\nombre": el nombre nuevo va en la misma subcarpeta.
                        let new_rel = match r.old.rfind('\\') {
                            Some(i) => format!("{}\\{new}", &r.old[..i]),
                            None => new.clone(),
                        };
                        self.release_previews(std::slice::from_ref(&old_path));
                        match shell::rename(&old_path, &new) {
                            Ok(new_path) => {
                                fsx::tags::moved(&old_path, &new_path);
                                if let Some((a, b)) = views::ext_change(&r.old, &new).filter(|_| !std::path::Path::new(&fsx::long_path(&new_path)).is_dir()) {
                                    // El atajo va como tecla en línea: fuera del texto traducido (lo que sigue a « · »).
                                    let msg = tf!("app.extension_cambiada", antes = a, despues = b);
                                    let text = msg.rsplit_once(" · ").map_or(msg.as_str(), |(m, _)| m).to_string();
                                    let action = Some((t!("cmd.undo").to_string(), Action::RunCommand("undo".into())));
                                    self.toast_with(ctx, ToastMsg { text, tone: design::Tone::Warn, keys: "Ctrl Z", action, at: 0.0 });
                                }
                                self.dirs.reload(&r.dir);
                                self.retarget_cols(&old_path, &new_path);
                                self.push_undo(Undo::Rename { dir: r.dir.clone(), old: r.old.clone(), new: new_rel.clone() });
                                let tab = self.tab();
                                if let Some(c) = tab.cols.iter_mut().find(|c| c.path == r.dir) {
                                    c.cursor = Some(new_rel);
                                    c.multi.clear();
                                }
                            }
                            Err(e) if e.contains("os error 32") || e.contains("os error 33") => {
                                // Otro programa lo tiene abierto: decir cuál y ofrecer reintentar.
                                self.rename = Some(Rename { dir: r.dir.clone(), old: r.old.clone(), buf: r.buf.clone(), first_frame: false });
                                let retry = (t!("app.volver_intentar").to_string(), Action::CommitRename);
                                self.locks = Some(super::tools::LocksDialog::new(vec![old_path], Some(t!("app.no_pudo_renombrar").into()), Some(retry), ctx));
                            }
                            Err(e) if crate::admin::is_access_denied(&e) => {
                                let to = fsx::join(&r.dir, &new_rel);
                                self.admin = Some((t!("app.windows_pide_permiso_administrador_renom").into(), crate::admin::AdminOp::Rename { from: old_path, to }));
                            }
                            Err(e) => self.toast_err(ctx, tf!("app.no_pudo_renombrar_error", error = e)),
                        }
                    }
                }
            }
            Action::Copy(paths, _) if paths.first().is_some_and(|p| fsx::archive::is_inside(p)) => {
                self.toast(ctx, t!("app.preparando_copia"));
                let result = self.service_result.clone();
                std::thread::spawn(move || {
                    let tmp: Vec<String> = paths.iter().filter_map(|p| fsx::archive::materialize(p)).collect();
                    let ok = !tmp.is_empty() && shell::clipboard_set_files(&tmp, false);
                    *result.lock() = Some(if ok { tp!(tmp.len(), "app.copiado_n") } else { t!("app.no_pudo_copiar").into() });
                });
            }
            Action::Copy(paths, cut) => {
                if shell::clipboard_set_files(&paths, cut) {
                    let n = paths.len();
                    self.cut = if cut { paths } else { Vec::new() };
                    self.toast_ok(ctx, if cut { tp!(n, "app.cortado_n") } else { tp!(n, "app.copiado_n") });
                }
            }
            Action::Paste(dest) => {
                if let Some((files, cut)) = shell::clipboard_get_files() {
                    if cut {
                        self.cut.clear();
                    }
                    // Pegar en la misma carpeta de donde se copió crea una copia ("nombre (2)").
                    let n = files.len();
                    self.enqueue_transfer(ctx, files, &dest, cut);
                    self.toast_ok(ctx, if cut { tp!(n, "app.moviendo_n") } else { tp!(n, "app.copiando_n") });
                }
            }
            Action::CopyPath(paths) => {
                ctx.copy_text(paths.join("\r\n"));
                self.toast_ok(ctx, t!("app.ruta_copiada"));
            }
            Action::Delete(paths, true) => {
                // Para siempre: primero se confirma (en el diálogo de Rayo).
                self.confirm_delete = Some(paths);
            }
            Action::Delete(paths, _) => {
                self.push_undo(Undo::Recycle(paths.clone(), shell::filetime_now()));
                self.release_previews(&paths);
                let dirs: Vec<String> = paths.iter().filter_map(|p| fsx::parent_of(p)).collect();
                let mgr = self.mgr.clone();
                let (report, admin_report) = (self.lock_report.clone(), self.admin_report.clone());
                let list = paths.clone();
                shell::file_op(FileOp::Recycle, paths, None, move |aborted| {
                    mgr.dirty.lock().extend(dirs.iter().map(|d| d.to_lowercase()));
                    if !aborted {
                        report_leftovers(list, false, &report, &admin_report);
                    }
                    mgr.wake_ui();
                });
            }
            Action::Properties(p) => shell::properties(&p),
            Action::NativeMenu(paths) => {
                self.pending_menu = Some((paths, shell::cursor_pos(), 0));
                ctx.request_repaint();
            }
            Action::NewFolder(dir) => match shell::new_folder(&dir) {
                Ok(p) => {
                    self.push_undo(Undo::NewFolder(p.clone()));
                    self.dirs.reload(&dir);
                    let name = fsx::file_name(&p);
                    let tab = self.tab();
                    if let Some(ci) = tab.cols.iter().position(|c| c.path == dir) {
                        tab.cols.truncate(ci + 1);
                        tab.cols[ci].cursor = Some(name.clone());
                        tab.cols[ci].multi.clear();
                        tab.cols[ci].scroll_to_cursor = true;
                        tab.active = ci;
                    }
                    self.rename = Some(Rename { dir, old: name.clone(), buf: name, first_frame: true });
                }
                Err(e) if crate::admin::is_access_denied(&e) => {
                    self.admin = Some((t!("app.windows_pide_permiso_administrador_crear").into(), crate::admin::AdminOp::NewFolder { dir: dir.clone() }));
                }
                Err(e) => self.toast_err(ctx, tf!("app.no_pudo_crear_carpeta", error = e)),
            },
            Action::Terminal(d) => shell::open_terminal(&d),
            Action::ShowInExplorer(p) => shell::reveal_in_explorer(&p),
            Action::ExplorerAt(d) => {
                shell::explorer_at(&d);
            }
            Action::AddFavorite(gi, p) => {
                if let Some(g) = self.cfg.groups.get_mut(gi) {
                    if !g.items.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                        // La fila nueva se lava con el acento suave, que se apaga.
                        let now = ctx.input(|i| i.time);
                        ctx.data_mut(|d| d.insert_temp(chrome::fav_added_key(), (gi, p.to_lowercase(), now)));
                        g.items.push(p);
                        g.collapsed = false;
                    }
                }
                self.save_cfg();
            }
            Action::RemoveFavorite(gi, ii) => {
                if let Some(g) = self.cfg.groups.get_mut(gi) {
                    if ii < g.items.len() {
                        g.items.remove(ii);
                    }
                }
                self.save_cfg();
            }
            Action::NewGroup => {
                self.cfg.groups.push(FavGroup { name: t!("comun.nuevo_grupo").into(), items: Vec::new(), collapsed: false });
                self.group_edit = Some((self.cfg.groups.len() - 1, t!("comun.nuevo_grupo").into()));
                // Crece en la barra lateral desde alto 0, con el campo ya enfocado.
                self.group_born = Some((self.cfg.groups.len() - 1, ctx.input(|i| i.time)));
            }
            Action::DeleteGroup(gi) => {
                if gi < self.cfg.groups.len() {
                    self.cfg.groups.remove(gi);
                }
                self.save_cfg();
            }
            Action::RenameGroup(gi) => {
                let name = self.cfg.groups.get(gi).map(|g| g.name.clone()).unwrap_or_default();
                self.group_edit = Some((gi, name));
            }
            Action::Eject(letter) => match shell::eject(letter) {
                Ok(()) => self.toast(ctx, tf!("app.puede_retirar_seguridad", letra = letter)),
                Err(e) => self.toast_err(ctx, tf!("app.no_pudo_expulsar", letra = letter, error = e)),
            },
            Action::SetView(v) => {
                self.cfg.view = v;
                self.remember_view();
                self.save_cfg();
                if v == ViewMode::Details {
                    // En detalles se muestra la carpeta enfocada.
                    let tab = self.tab();
                    let a = tab.active.min(tab.cols.len() - 1);
                    if a + 1 < tab.cols.len() {
                        let keep = tab.cols[a].cursor.clone();
                        tab.cols.truncate(a + 1);
                        tab.cols[a].cursor = keep;
                    }
                }
            }
            Action::Prefetch(path) => {
                // Solo lo que no está ya leído, y nada de red (puede tardar y ocupar al lector).
                if self.dirs.state(&path).is_none() && !path.starts_with("\\\\") {
                    self.dirs.request(&path);
                }
            }
            Action::Unblock(paths) => {
                let n = fsx::props::unblock_all(&paths);
                // El visor (PDF, Office) se vuelve a abrir, ahora sin el bloqueo.
                if let Some(p) = &self.player {
                    p.release(&paths);
                }
                if let Some(h) = &self.prevhost {
                    h.release(&paths);
                    let mut st = h.status.lock();
                    st.retain(|k, _| !paths.iter().any(|p| k.eq_ignore_ascii_case(p) || k.to_lowercase().starts_with(&format!("{}\\", p.to_lowercase()))));
                }
                if n == 0 {
                    self.toast(ctx, t!("app.nada_bloqueado"));
                } else {
                    self.toast(ctx, tp!(n, "app.desbloqueados", n = fsx::thousands(n)));
                }
            }
            Action::SaveColumns(c) => {
                self.cfg.columns = c;
                self.save_cfg();
            }
            Action::SetSort(k) => {
                if self.cfg.sort == k {
                    self.cfg.sort_desc ^= true;
                } else {
                    self.cfg.sort = k;
                    self.cfg.sort_desc = matches!(k, crate::fsx::SortKey::Modified | crate::fsx::SortKey::Size);
                }
                self.remember_view();
                self.save_cfg();
            }
            Action::ToggleTheme => {
                self.cfg.dark ^= true;
                self.t = Theme::get(self.cfg.dark);
                theme::apply_style(ctx, &self.t);
                super::win::set_background([self.t.bg.r(), self.t.bg.g(), self.t.bg.b()]);
                if let Some(h) = &self.prevhost {
                    h.set_background([self.t.sidebar.r(), self.t.sidebar.g(), self.t.sidebar.b()]);
                    h.unload();
                }
                if let Some(h) = self.hwnd {
                    dark_title_bar(h, self.cfg.dark);
                }
                native_menu_theme(self.cfg.dark);
                self.save_cfg();
            }
            // Como los demás ajustes: se guardan enseguida (por si el proceso se corta).
            Action::TogglePreview => {
                self.cfg.show_preview ^= true;
                self.save_cfg();
            }
            Action::ToggleHidden => {
                self.cfg.show_hidden ^= true;
                self.save_cfg();
            }
            Action::Back => self.tab().go_back(),
            Action::Forward => self.tab().go_forward(),
            Action::Up => self.tab().go_up(),
            Action::SetResultSort(k) => {
                let s = &mut self.tab().search;
                if s.sort == k {
                    s.desc ^= true;
                } else {
                    s.sort = k;
                    s.desc = matches!(k, crate::index::ResultSort::Size | crate::index::ResultSort::Modified);
                }
                s.cursor = 0;
                s.scroll_to_cursor = true;
            }
            Action::LoadAllResults => self.tab().search.want_full = true,
            Action::InstallService | Action::UninstallService => {
                let install = matches!(a, Action::InstallService);
                let mgr = self.mgr.clone();
                let ctx2 = ctx.clone();
                let result = self.service_result.clone();
                self.toast(ctx, if install { t!("app.instalando_servicio_acepta_aviso_windows") } else { t!("app.quitando_servicio") });
                std::thread::spawn(move || {
                    let r = shell::run_self_elevated(if install { "--install-service" } else { "--uninstall-service" });
                    let msg = match r {
                        Ok(0) if install => t!("app.indice_instantaneo_activado_mantiene_dia").to_string(),
                        Ok(0) => t!("app.servicio_quitado").to_string(),
                        Ok(_) => t!("app.no_pudo_completar_operacion").to_string(),
                        Err(e) => e,
                    };
                    *result.lock() = Some(msg);
                    mgr.recheck.store(true, Ordering::Relaxed);
                    ctx2.request_repaint();
                });
            }
            Action::Refresh => {
                let paths: Vec<String> = self.tabs[self.cur].cols.iter().map(|c| c.path.clone()).collect();
                for p in paths {
                    self.dirs.reload(&p);
                }
                self.tex.clear();
            }
        }
    }

    /// Ejecuta un comando del catálogo (menú o paleta).
    fn run_command(&mut self, ctx: &egui::Context, id: &'static str, t: super::commands::Target) {
        if id == "new_collection" {
            return self.apply(ctx, Action::NewCollection(t.paths));
        }
        if id == "add_to_shelf" {
            return self.apply(ctx, Action::ShelfAdd(t.paths));
        }
        if id == "customize_toolbar" {
            self.toolbar_dlg = true;
            return;
        }
        if id == "quad" {
            return self.apply(ctx, Action::ToggleQuad);
        }
        if id == "terminal_panel" {
            return self.apply(ctx, Action::ToggleTerminal);
        }
        use super::tools::{CompareTool, DupesTool, Tool};
        let first = t.paths.first().cloned();
        let is_dir = |p: &str| std::path::Path::new(&fsx::long_path(p)).is_dir();
        let a = match id {
            "open" => {
                // La primera carpeta se abre aquí; las demás, en pestañas.
                let mut navigated = false;
                for p in &t.paths {
                    let d = is_dir(p);
                    if d && navigated {
                        self.apply(ctx, Action::NewTab(Some(p.clone())));
                        continue;
                    }
                    navigated |= d;
                    self.apply(ctx, Action::Open { path: p.clone(), is_dir: d });
                }
                return;
            }
            "open_with" => match first {
                Some(p) => Action::OpenWith(p),
                None => return,
            },
            "open_tab" => {
                for p in &t.paths {
                    if is_dir(p) {
                        self.apply(ctx, Action::NewTab(Some(p.clone())));
                    } else {
                        self.apply(ctx, Action::NewTab(fsx::parent_of(p)));
                        self.apply(ctx, Action::Reveal(p.clone()));
                    }
                }
                return;
            }
            "quicklook" => Action::QuickLook,
            "copy" => Action::Copy(t.paths, false),
            "cut" => Action::Copy(t.paths, true),
            "paste" => Action::Paste(t.dir),
            "copy_path" => Action::CopyPath(if t.paths.is_empty() { vec![t.dir] } else { t.paths }),
            "rename" => match first.as_deref().and_then(|p| fsx::parent_of(p).map(|d| (d, fsx::file_name(p)))) {
                Some((d, n)) => Action::StartRename(d, n),
                None => return,
            },
            "batch_rename" => return self.open_batch(ctx, &t),
            "undo" => return self.undo(ctx),
            "recycle" => Action::OpenRecycle,
            "unblock" => Action::Unblock(if t.paths.is_empty() { vec![t.dir.clone()] } else { t.paths.clone() }),
            "who_uses" => {
                if !t.paths.is_empty() {
                    self.locks = Some(super::tools::LocksDialog::new(t.paths, None, None, ctx));
                }
                return;
            }
            "hash" => {
                let files: Vec<String> = t.paths.iter().filter(|p| std::path::Path::new(&fsx::long_path(p)).is_file()).cloned().collect();
                if files.is_empty() {
                    self.toast(ctx, t!("app.elige_uno_mas_archivos"));
                } else {
                    self.hash = Some(super::tools::HashDialog::new(files, ctx));
                }
                return;
            }
            "paste_link" | "link_other" => {
                let (targets, dest) = if id == "paste_link" {
                    (shell::clipboard_get_files().map(|f| f.0).unwrap_or_default(), t.dir.clone())
                } else {
                    (t.paths.clone(), self.other_path().unwrap_or_default())
                };
                if targets.is_empty() || dest.is_empty() {
                    self.toast(ctx, if id == "paste_link" { t!("app.primero_copia_ctrl_c_quieres") } else { t!("app.elige_enlazar") });
                    return;
                }
                let (mut made, mut kinds, mut errors) = (Vec::new(), Vec::new(), Vec::new());
                for target in targets {
                    let link = fsx::links::link_path(&dest, &target);
                    match fsx::links::make(&target, &link) {
                        Ok(kind) => {
                            made.push(link);
                            if !kinds.contains(&kind) {
                                kinds.push(kind);
                            }
                        }
                        Err(e) => errors.push(e),
                    }
                }
                self.dirs.reload(&dest);
                if !made.is_empty() {
                    let n = made.len();
                    self.push_undo(Undo::Copied(made));
                    self.toast(ctx, tp!(n, "app.enlaces_creados", tipos = kinds.join(", ")));
                } else if let Some(e) = errors.first() {
                    self.toast_err(ctx, tf!("app.no_pudo_crear_enlace", error = e));
                }
                return;
            }
            "flat" => Action::ToggleFlat,
            "view_default" => {
                self.cfg.default_view = super::config::FolderView { view: self.cfg.view, sort: self.cfg.sort, desc: self.cfg.sort_desc };
                self.cfg.folder_views.clear();
                for t in &mut self.tabs {
                    t.view = None;
                }
                self.save_cfg();
                self.toast(ctx, t!("app.esta_vista_este_orden_son"));
                return;
            }
            "recent" => Action::OpenRecent,
            "select_all" | "invert_selection" => {
                let (ci, _, list) = self.active_list();
                let selected: std::collections::HashSet<String> = self.tabs[self.cur].active_col().selected().into_iter().collect();
                let names = list.iter().filter(|e| id == "select_all" || !selected.contains(&e.name)).map(|e| e.name.clone()).collect();
                Action::SetSelection { col: ci, names }
            }
            "select_pattern" => {
                self.pattern = Some((String::new(), false, true));
                return;
            }
            "quit" => {
                crate::instance::request_quit();
                return;
            }
            "resident" => {
                self.cfg.stay_resident ^= true;
                self.save_cfg();
                let msg = if self.cfg.stay_resident {
                    t!("app.cerrar_rayo_queda_segundo_plano")
                } else {
                    t!("app.cerrar_rayo_cierra_todo")
                };
                self.toast(ctx, msg);
                return;
            }
            "default_explorer" => {
                self.default_dlg = Some(true);
                return;
            }
            "language" => {
                self.lang_dlg = Some(super::language::LangDialog::new());
                return;
            }
            "install" => {
                if crate::install::is_installed_copy() {
                    self.toast(ctx, t!("app.este_ya_rayo_instalado"));
                } else {
                    self.install_and_restart(ctx);
                }
                return;
            }
            "autostart" => {
                let on = !self.cfg.start_with_windows;
                match crate::instance::set_autostart(on) {
                    Ok(()) => {
                        self.cfg.start_with_windows = on;
                        self.save_cfg();
                        self.toast(ctx, if on { t!("app.rayo_iniciara_windows_oculto_listo") } else { t!("app.rayo_ya_no_inicia_windows") });
                    }
                    Err(e) => self.toast_err(ctx, tf!("app.no_pudo_cambiar_inicio_windows", error = e)),
                }
                return;
            }
            "extract_here" | "extract_folder" => {
                // Lo de adentro de un comprimido sale junto al comprimido; un comprimido, en su carpeta.
                let mut inside = Vec::new();
                let mut whole = Vec::new();
                for p in &t.paths {
                    match fsx::archive::split(p) {
                        Some((a, inner)) if !inner.is_empty() => inside.push((a, p.clone())),
                        Some(_) => whole.push(p.clone()),
                        None => {}
                    }
                }
                if let Some((a, _)) = inside.first() {
                    let dest = fsx::parent_of(a).unwrap_or_default();
                    let dest = if id == "extract_folder" { fsx::join(&dest, &stem(a)) } else { dest };
                    let id = self.xfer.enqueue_extract(inside.into_iter().map(|x| x.1).collect(), Vec::new(), dest);
                    self.awaiting.push((id, false));
                }
                if !whole.is_empty() {
                    let rels = whole.iter().map(|p| if id == "extract_folder" { stem(p) } else { String::new() }).collect();
                    let dest = fsx::parent_of(&whole[0]).unwrap_or(t.dir.clone());
                    let jid = self.xfer.enqueue_extract(whole, rels, dest);
                    self.awaiting.push((jid, false));
                }
                self.toast(ctx, t!("app.extrayendo"));
                return;
            }
            "compress" => {
                if t.paths.is_empty() || self.read_only(ctx, &t.dir) {
                    return;
                }
                let name = if t.paths.len() == 1 { stem(&t.paths[0]) } else { fsx::file_name(&t.dir) };
                let zip = shell_free_name(&fsx::join(&t.dir, &format!("{name}.zip")));
                let id = self.xfer.enqueue_compress(t.paths, zip.clone());
                self.awaiting.push((id, false));
                self.toast(ctx, tf!("comun.comprimiendo", nombre = fsx::file_name(&zip)));
                return;
            }
            "new_folder" => Action::NewFolder(t.dir),
            "delete" => Action::Delete(t.paths, false),
            "properties" => Action::Properties(first.unwrap_or(t.dir)),
            "native_menu" => Action::NativeMenu(t.paths),
            "copy_other" => Action::SendToOther { paths: t.paths, mv: false },
            "move_other" => Action::SendToOther { paths: t.paths, mv: true },
            "open_other" => {
                if let Some(o) = self.other_pane() {
                    let ti = self.pane[o];
                    if self.tabs[ti].tool.is_none() {
                        self.tabs[ti].search.text.clear();
                        self.tabs[ti].navigate(&t.dir, true);
                    }
                }
                return;
            }
            "compare" | "compare_other" => {
                let right = self.other_path().filter(|o| !o.eq_ignore_ascii_case(&t.dir)).unwrap_or_default();
                let tool = Tool::Compare(CompareTool::new(t.dir.clone(), right, ctx));
                return self.open_tool(ctx, t.dir, tool);
            }
            "dupes_here" | "dupes_drive" => {
                let (scope, min) = if id == "dupes_drive" { (format!("{}\\", t.dir.get(..2).unwrap_or("C:")), 1 << 20) } else { (t.dir.clone(), 1) };
                let tool = Tool::Dupes(DupesTool::new(scope.clone(), min, &self.mgr, ctx));
                return self.open_tool(ctx, scope, tool);
            }
            "space" => {
                // Qué ocupa espacio: detalles, de mayor a menor, con barras.
                self.cfg.sort = fsx::SortKey::Size;
                self.cfg.sort_desc = true;
                self.cfg.space_bars = true;
                self.apply(ctx, Action::SetView(ViewMode::Details));
                if !self.tabs[self.cur].path().eq_ignore_ascii_case(&t.dir) {
                    self.apply(ctx, Action::Navigate(t.dir));
                }
                self.save_cfg();
                return;
            }
            "transfers" => {
                self.show_transfers = true;
                return;
            }
            "terminal" => Action::Terminal(t.dir),
            "explorer" => match first {
                Some(p) if t.paths.len() == 1 => Action::ShowInExplorer(p),
                _ => Action::ExplorerAt(t.dir),
            },
            "favorite" => {
                if self.cfg.groups.is_empty() {
                    self.cfg.groups.push(FavGroup { name: t!("comun.favoritos").into(), items: Vec::new(), collapsed: false });
                }
                Action::AddFavorite(0, if t.single_dir { first.unwrap_or(t.dir) } else { t.dir })
            }
            "view_columns" => Action::SetView(ViewMode::Columns),
            "view_details" => Action::SetView(ViewMode::Details),
            "view_grid" => Action::SetView(ViewMode::Grid),
            "split" => Action::ToggleSplit,
            "preview" => Action::TogglePreview,
            "hidden" => Action::ToggleHidden,
            "space_bars" => {
                self.cfg.space_bars ^= true;
                self.save_cfg();
                return;
            }
            "ql_autoplay" => {
                self.cfg.quicklook.autoplay ^= true;
                self.save_cfg();
                return;
            }
            "theme" => Action::ToggleTheme,
            "new_tab" => Action::NewTab(None),
            "close_tab" => Action::CloseTab(self.cur),
            "move_tab_left" => Action::MoveTabStep(-1),
            "move_tab_right" => Action::MoveTabStep(1),
            "move_tab_other" => Action::MoveTabOther,
            "refresh" => Action::Refresh,
            "search" => {
                self.tab().search.focus = true;
                return;
            }
            "service" => {
                let mode = self.mgr.mode();
                if mode.contains(crate::index::MODE_WATCH) {
                    Action::InstallService
                } else {
                    self.toast(ctx, tf!("app.indice_ya_mantiene_dia", modo = crate::index::mode_label(&mode)));
                    return;
                }
            }
            _ => return,
        };
        self.apply(ctx, a);
    }

    /// Dentro de un comprimido no se puede escribir: avisa y devuelve true.
    fn read_only(&mut self, ctx: &egui::Context, dir: &str) -> bool {
        if fsx::archive::split(dir).is_some() {
            self.toast(ctx, t!("app.comprimidos_son_solo_lectura_extrae"));
            return true;
        }
        false
    }

    /// ¿Se puede poner el cursor en este elemento sin abrir columnas? (en la vista de
    /// columnas, enfocar una carpeta abre su contenido a la derecha y movería todo).
    fn cursor_ok(&mut self, col: usize, name: &str) -> bool {
        if self.cfg.view != ViewMode::Columns {
            return true;
        }
        let Some(path) = self.tabs[self.cur].cols.get(col).map(|c| c.path.clone()) else { return false };
        self.view_of(&path).iter().any(|e| e.name == name && !e.is_dir)
    }

    fn push_undo(&mut self, u: Undo) {
        self.undo.push(u);
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    /// Las columnas que mostraban una ruta (o algo dentro) pasan a la nueva.
    fn retarget_cols(&mut self, old_path: &str, new_path: &str) {
        let old_lower = old_path.to_lowercase();
        for tab in &mut self.tabs {
            for c in &mut tab.cols {
                let l = c.path.to_lowercase();
                if l == old_lower || l.starts_with(&format!("{old_lower}\\")) {
                    c.path = format!("{new_path}{}", &c.path[old_path.len()..]);
                }
            }
        }
    }

    /// Posición del cursor dentro de la ventana (en puntos de egui), leída de Windows:
    /// durante un arrastre desde otra app la ventana no recibe movimientos del ratón.
    fn cursor_in_window(&self, ctx: &egui::Context) -> Option<egui::Pos2> {
        let hwnd = self.hwnd?;
        let (x, y) = shell::cursor_pos();
        let mut p = windows::Win32::Foundation::POINT { x, y };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
        }
        let ppp = ctx.pixels_per_point();
        Some(egui::pos2(p.x as f32 / ppp, p.y as f32 / ppp))
    }

    /// El menú de clic derecho: una ventana para el menú y otra para cada submenú abierto,
    /// junto al cursor y dentro del área útil de su monitor (sale por fuera de Rayo).
    fn show_menu(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        use super::ctxmenu::{self, Row};
        let Some(mut m) = self.menu.take() else { return };
        let t = self.t;
        let now = ctx.input(|i| i.time);
        let (paths, background) = m.req.shell_key();
        let native = self.shell_menus.as_ref().and_then(|s| s.get(&paths, background));
        let loading = native.is_none() && self.shell_menus.is_some();
        let groups: Vec<String> = self.cfg.groups.iter().map(|g| g.name.clone()).collect();
        let hidden = self.cfg.menu_hidden.clone();
        let pins = self.cfg.menu_pins.clone();
        let b = ctxmenu::BuildCx { groups: &groups, split: self.cfg.split, native: native.as_deref(), hidden: &hidden, show_hidden: m.show_hidden };
        let (rayo, natives, hidden_count) = ctxmenu::build(&m.req, &b);
        let natives = natives.unwrap_or_default();
        let ppp = ctx.pixels_per_point();
        let wa = super::win::work_area_at(m.anchor.0, m.anchor.1);
        let mut area = egui::Rect::from_min_max(egui::pos2(wa.left as f32 / ppp, wa.top as f32 / ppp), egui::pos2(wa.right as f32 / ppp, wa.bottom as f32 / ppp));
        if super::capture::inline_menus() {
            // Capturando, el menú va dentro de la ventana: tiene que entrar en ella.
            area = ctx.input(|i| i.viewport().inner_rect).unwrap_or(area);
        }
        let anchor = egui::pos2(m.anchor.0 as f32 / ppp, m.anchor.1 as f32 / ppp);

        // Niveles: el menú y los submenús abiertos (cada uno con sus filas).
        let mut levels: Vec<(Vec<Row>, egui::Pos2, egui::Vec2)> = Vec::new();
        let rows0 = ctxmenu::top_rows(&rayo, &natives, &pins, &m.query, loading, hidden_count, m.show_hidden);
        let mut size0 = ctxmenu::measure(ctx, &rows0, true);
        size0.y = size0.y.min(area.height() - 8.0);
        // Hacia abajo y a la derecha del cursor; si no entra, hacia arriba / a la izquierda.
        let mut p0 = anchor;
        if p0.x + size0.x > area.right() {
            p0.x = (anchor.x - size0.x).max(area.left());
        }
        if p0.y + size0.y > area.bottom() {
            p0.y = if anchor.y - size0.y >= area.top() { anchor.y - size0.y } else { (area.bottom() - 4.0 - size0.y).max(area.top()) };
        }
        levels.push((rows0, p0, size0));
        for (depth, &(k, row_top)) in m.subs.clone().iter().enumerate() {
            let (parent_rows, ppos, psize) = (&levels[depth].0, levels[depth].1, levels[depth].2);
            let children = match parent_rows.get(k) {
                Some(Row::Item { e, .. }) if !e.children.is_empty() => &e.children,
                _ => {
                    m.subs.truncate(depth);
                    break;
                }
            };
            let rows = ctxmenu::sub_rows(children, &pins);
            let mut size = ctxmenu::measure(ctx, &rows, false);
            size.y = size.y.min(area.height() - 8.0);
            let mut p = egui::pos2(ppos.x + psize.x - 3.0, ppos.y + row_top - ctxmenu::PAD);
            if p.x + size.x > area.right() {
                p.x = (ppos.x - size.x + 3.0).max(area.left());
            }
            if p.y + size.y > area.bottom() {
                p.y = (area.bottom() - size.y).max(area.top());
            }
            levels.push((rows, p, size));
        }

        let mut close = false;
        let mut any_focus = false;
        let mut run = None;
        for depth in 0..levels.len() {
            let (rows, pos, size) = (&levels[depth].0, levels[depth].1, levels[depth].2);
            let title = format!("rayo-menu-{depth}");
            let open_sub = m.subs.get(depth).map(|s| s.0);
            let first = depth == 0 && now - m.opened < 0.05;
            let builder = egui::ViewportBuilder::default()
                .with_title(title.clone())
                .with_decorations(false)
                .with_resizable(false)
                .with_taskbar(false)
                .with_always_on_top()
                .with_active(depth == 0)
                .with_position(pos)
                .with_inner_size(size);
            let query = &mut m.query;
            if super::capture::inline_menus() {
                // Capturando: el mismo menú, dentro de la ventana principal (la captura no ve otras ventanas).
                let inner = ctx.input(|i| i.viewport().inner_rect).unwrap_or(egui::Rect::ZERO);
                let mut out = ctxmenu::LevelOut::default();
                egui::Area::new(Id::new(("captura-menu", depth))).order(egui::Order::Foreground).fixed_pos(pos - inner.min.to_vec2()).show(ctx, |ui| {
                    // Con sombra y esquinas redondeadas, como lo deja Windows (ver `win::style_menu_window`).
                    design::popover_frame(&t).inner_margin(ctxmenu::PAD).show(ui, |ui| {
                        let body = size - vec2(2.0 * ctxmenu::PAD + 2.0, 2.0 * ctxmenu::PAD + 2.0);
                        ui.set_min_size(body);
                        ui.set_max_size(body);
                        let enter = if depth == 0 { ctxmenu::search_box(ui, &t, query, first) } else { false };
                        egui::ScrollArea::vertical().id_salt(("captura-menu-scroll", depth)).auto_shrink([false, false]).show(ui, |ui| {
                            out = ctxmenu::draw_rows(ui, &t, rows, open_sub, enter);
                        });
                    });
                });
                if let Some((k, rect)) = out.hover_sub {
                    if m.subs.get(depth).map(|s| s.0) != Some(k) {
                        m.subs.truncate(depth);
                        m.subs.push((k, rect.top() - (pos.y - inner.min.y)));
                    }
                }
                any_focus = true;
                continue;
            }
            let (out, focused, esc) = ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(&title), builder, |vctx, _class| {
                let mut out = ctxmenu::LevelOut::default();
                egui::CentralPanel::default().frame(ctxmenu::frame(&t)).show(vctx, |ui| {
                    let enter = if depth == 0 { ctxmenu::search_box(ui, &t, query, first) } else { false };
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        out = ctxmenu::draw_rows(ui, &t, rows, open_sub, enter);
                    });
                });
                let focused = vctx.input(|i| i.viewport().focused.unwrap_or(false));
                let esc = vctx.input(|i| i.key_pressed(egui::Key::Escape));
                (out, focused, esc)
            });
            if m.styled & (1 << depth) == 0 && super::win::style_menu_window(&title, depth == 0) {
                m.styled |= 1 << depth;
            }
            any_focus |= focused;
            close |= esc;
            if let Some((k, rect)) = out.hover_sub {
                if m.subs.get(depth).map(|s| s.0) != Some(k) {
                    m.subs.truncate(depth);
                    m.subs.push((k, rect.top()));
                    m.styled &= (1u32 << (depth + 1)) - 1;
                }
            } else if out.hover_leaf {
                m.subs.truncate(depth);
                m.styled &= (1u32 << (depth + 1)) - 1;
            }
            if let Some(key) = out.toggle_pin {
                actions.push(Action::TogglePin(key));
            }
            if let Some(key) = out.toggle_hidden {
                match self.cfg.menu_hidden.iter().position(|k| *k == key) {
                    Some(i) => {
                        self.cfg.menu_hidden.remove(i);
                    }
                    None => self.cfg.menu_hidden.push(key),
                }
                self.save_cfg();
            }
            if out.toggle_show_hidden {
                m.show_hidden ^= true;
            }
            if out.run.is_some() {
                run = out.run;
            }
        }
        // Se cierra al elegir algo, con Esc o al hacer clic en cualquier otro lado.
        if let Some(r) = run {
            close = true;
            match r {
                ctxmenu::Run::Cmd(id, t) => actions.push(Action::Command(id, t)),
                ctxmenu::Run::Act(a) => actions.push(a),
                ctxmenu::Run::Shell(token, id) => actions.push(Action::ShellInvoke(token, id)),
            }
        }
        if !any_focus && now - m.opened > 0.35 {
            close = true;
        }
        if !close {
            self.menu = Some(m);
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Instala (o actualiza) y vuelve a abrirse desde la carpeta de instalación.
    fn install_and_restart(&mut self, ctx: &egui::Context) {
        match crate::install::install().and_then(|_| crate::install::launch_installed()) {
            Ok(()) => {
                self.cfg.portable = false;
                self.save_cfg();
                crate::instance::shutdown();
                std::process::exit(0);
            }
            Err(e) => self.toast_err(ctx, tf!("app.no_pudo_instalar", error = e)),
        }
    }

    /// La primera vez (sin instalar): instalar en el usuario o usarlo así, portátil.
    fn first_run_dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let mut choice: Option<bool> = None;
        design::dialog(ctx, &t, "first-run", DialogW::S, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::FOLDER, design::Tone::Accent, t!("app.bienvenido_rayo"), None);
            ui.add_space(sp::L);
            design::dialog_body(ui, &t, t!("app.instalas_queda_menu_inicio_aplicaciones"));
            ui.add_space(sp::S);
            design::dialog_help(ui, &t, t!("app.sin_instalar_funciona_igual_como"));
            design::dialog_footer(ui, |_| {}, |ui| {
                if design::button(ui, &t, design::Kind::Primary, "", t!("app.instalar"), true).clicked() {
                    choice = Some(true);
                }
                if design::button(ui, &t, design::Kind::Secondary, "", t!("app.usar_sin_instalar"), true).clicked() {
                    choice = Some(false);
                }
            });
        });
        match choice {
            Some(true) => {
                self.first_run = false;
                self.install_and_restart(ctx);
            }
            Some(false) => {
                self.first_run = false;
                self.cfg.portable = true;
                self.save_cfg();
            }
            None => {}
        }
    }

    /// "¿Borrar para siempre?" Enter borra, Esc cancela.
    fn confirm_delete_dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let Some(paths) = self.confirm_delete.clone() else { return };
        let what = if paths.len() == 1 { format!("«{}»", fsx::file_name(&paths[0])) } else { tf!("comun.elementos", n = paths.len()) };
        let (mut close, mut go) = (false, ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)));
        let modal = design::dialog(ctx, &t, "confirm-delete", DialogW::S, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::WARNING, design::Tone::Danger, t!("app.borrar_para_siempre"), None);
            ui.add_space(sp::L);
            design::dialog_body(ui, &t, &tf!("app.borrar_para_siempre_detalle", que = what));
            design::dialog_footer(ui, |_| {}, |ui| {
                if design::button(ui, &t, design::Kind::Danger, egui_phosphor::regular::TRASH, t!("app.boton_borrar_para_siempre"), true).clicked() {
                    go = true;
                }
                if design::button(ui, &t, design::Kind::Secondary, "", t!("comun.cancelar"), true).clicked() {
                    close = true;
                }
            });
        });
        if modal.should_close() {
            close = true;
        }
        if go {
            self.confirm_delete = None;
            self.release_previews(&paths);
            let id = self.xfer.enqueue_delete(paths.clone());
            self.deleting.push((id, paths));
        } else if close {
            self.confirm_delete = None;
        }
    }

    /// Borrados para siempre que terminaron: si algo quedó, decir quién lo tiene abierto o
    /// ofrecer repetirlo como administrador.
    fn check_deletes(&mut self) {
        if self.deleting.is_empty() {
            return;
        }
        let jobs = self.xfer.snapshot();
        let (report, admin_report, mgr) = (self.lock_report.clone(), self.admin_report.clone(), self.mgr.clone());
        self.deleting.retain(|(id, paths)| {
            let done = jobs.iter().find(|j| j.id == *id).is_none_or(|j| j.finished());
            if done && jobs.iter().find(|j| j.id == *id).is_none_or(|j| j.state != transfer::State::Canceled) {
                let (list, report, admin_report, mgr) = (paths.clone(), report.clone(), admin_report.clone(), mgr.clone());
                std::thread::spawn(move || {
                    report_leftovers(list, true, &report, &admin_report);
                    mgr.wake_ui();
                });
            }
            !done
        });
    }

    /// Elegir los botones de la barra (comandos del catálogo) y su orden.
    fn toolbar_dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let mut close = false;
        let mut changed = false;
        let mut list = self.cfg.toolbar.clone();
        let shortcuts = self.cfg.shortcuts.clone();
        // La fila que se movió (o cambió de lista) lleva un lavado de hover que se apaga.
        let now = ctx.input(|i| i.time);
        let moved_key = |id: &str| Id::new(("tb-moved", id.to_string()));
        let mut moved: Option<String> = None;
        let wash = |ui: &mut Ui, id: &str, top: f32| {
            if let Some(at) = ctx.data(|d| d.get_temp::<f64>(moved_key(id))) {
                let a = 1.0 - super::motion::since(ctx, at, dur::SLOW);
                if a > 0.0 {
                    let r = egui::Rect::from_min_max(egui::pos2(ui.max_rect().left(), top), egui::pos2(ui.max_rect().right(), ui.cursor().top()));
                    ui.painter().rect_filled(r, design::radius::M, t.hover.gamma_multiply(a));
                }
            }
        };
        let modal = design::dialog(ctx, &t, "customize-toolbar", DialogW::M, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::SLIDERS_HORIZONTAL, design::Tone::Accent, t!("app.barra_titulo"), None);
            ui.add_space(sp::L);
            design::dialog_body(ui, &t, t!("app.barra_explicacion"));
            ui.add_space(sp::M);
            // Una tarjeta con dos grupos: los elegidos (en su orden, con flechas) y el resto.
            design::card_frame(&t).inner_margin(egui::Margin::same(sp::XS as i8)).show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(360.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let chosen = list.clone();
                    if !chosen.is_empty() {
                        design::menu_title(ui, &t, t!("app.barra_en_la_barra"));
                    }
                    for (k, id) in chosen.iter().enumerate() {
                        let Some(c) = super::commands::ALL.iter().find(|c| c.id == id) else { continue };
                        let keys = super::commands::shortcut_of(c.id, &shortcuts);
                        let top = ui.cursor().top();
                        let (toggle, up, down) = toolbar_row(ui, &t, Id::new(("tb-on", c.id)), true, c.icon, c.label(), &keys, Some((k > 0, k + 1 < chosen.len())));
                        wash(ui, c.id, top);
                        if toggle {
                            list.retain(|x| x != id);
                            changed = true;
                            moved = Some(c.id.to_string());
                        } else if up {
                            list.swap(k, k - 1);
                            changed = true;
                            moved = Some(c.id.to_string());
                        } else if down {
                            list.swap(k, k + 1);
                            changed = true;
                            moved = Some(c.id.to_string());
                        }
                    }
                    if !chosen.is_empty() {
                        design::menu_sep(ui, &t);
                    }
                    design::menu_title(ui, &t, t!("app.barra_disponibles"));
                    for c in super::commands::ALL.iter().filter(|c| !chosen.iter().any(|x| x == c.id) && c.id != "customize_toolbar") {
                        let keys = super::commands::shortcut_of(c.id, &shortcuts);
                        let top = ui.cursor().top();
                        let added = toolbar_row(ui, &t, Id::new(("tb-off", c.id)), false, c.icon, c.label(), &keys, None).0;
                        wash(ui, c.id, top);
                        if added {
                            list.push(c.id.to_string());
                            changed = true;
                            moved = Some(c.id.to_string());
                            ctx.data_mut(|d| d.insert_temp(Id::new("tb-count"), now));
                        }
                    }
                });
            });
            let n = list.len();
            // Al agregar uno, el conteo se enciende y vuelve a `dim`.
            let lit = ctx.data(|d| d.get_temp::<f64>(Id::new("tb-count"))).map_or(1.0, |at| super::motion::since(ctx, at, dur::SLOW));
            design::dialog_footer(
                ui,
                |ui| {
                    ui.label(egui::RichText::new(tp!(n, "app.barra_botones", n = n)).font(text::small()).color(t.text.lerp_to_gamma(t.dim, lit)));
                },
                |ui| {
                    if design::button(ui, &t, design::Kind::Primary, "", t!("comun.listo"), true).clicked() {
                        close = true;
                    }
                },
            );
        });
        if modal.should_close() {
            close = true;
        }
        if let Some(id) = moved {
            ctx.data_mut(|d| d.insert_temp(moved_key(&id), now));
        }
        if changed {
            self.cfg.toolbar = list;
            self.save_cfg();
        }
        if close {
            self.toolbar_dlg = false;
        }
    }

    /// Conecta en otro hilo (un servidor puede tardar) y, al terminar, abre la carpeta.
    fn connect(&mut self, ctx: &egui::Context, i: usize, c: fsx::remote::Connection, password: Option<String>, remember: bool) {
        let (out, ctx2) = (self.conn_result.clone(), ctx.clone());
        self.toast(ctx, tf!("app.conectando", nombre = if c.name.is_empty() { c.host.clone() } else { c.name.clone() }));
        std::thread::spawn(move || {
            let r = fsx::remote::connect(&c, password.as_deref(), remember);
            *out.lock() = Some((i, r));
            ctx2.request_repaint();
        });
    }

    /// Lo que devolvió una conexión: abrirla, o volver al formulario con el error.
    fn poll_connect(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some((i, r)) = self.conn_result.lock().take() else { return };
        match r {
            Ok(unc) => actions.push(Action::NewTab(Some(unc))),
            Err(e) => {
                if let Some(c) = self.cfg.connections.get(i).cloned() {
                    self.conn_form = Some((Some(i), c, String::new(), true, e));
                } else {
                    self.toast_err(ctx, tf!("app.no_pudo", error = e));
                }
            }
        }
    }

    /// El formulario de una conexión.
    fn connection_dialog(&mut self, ctx: &egui::Context) {
        use fsx::remote::Kind;
        let t = self.t;
        let Some((idx, mut c, mut pw, mut remember, err)) = self.conn_form.take() else { return };
        let (mut close, mut save, mut go) = (false, false, false);
        let modal = design::dialog(ctx, &t, "connection", DialogW::M, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::PLUGS_CONNECTED, design::Tone::Accent, if idx.is_some() { t!("barra.editar_conexion") } else { t!("conexion.titulo_nueva") }, None);
            ui.add_space(sp::L);
            super::widgets::segmented(ui, &t, &mut c.kind, &[(Kind::Smb, "SMB", t!("conexion.ayuda_smb")), (Kind::WebDav, "WebDAV", t!("conexion.ayuda_webdav")), (Kind::Sftp, "SFTP", t!("conexion.ayuda_sftp"))]);
            ui.add_space(sp::L);
            // Campos: rótulo encima; servidor con puerto y usuario con contraseña, de a dos.
            let field = |ui: &mut Ui, id: &str, glyph: &'static str, hint: &str, buf: &mut String| {
                super::widgets::field(ui, &t, buf, super::widgets::Field::new(("conn", id), glyph, hint));
            };
            let full = ui.available_width();
            let port_w = 96.0;
            let half = (full - sp::S) / 2.0;
            ui.spacing_mut().item_spacing = vec2(sp::S, sp::M);
            design::labeled(ui, &t, t!("conexion.nombre"), full, |ui| field(ui, "name", egui_phosphor::regular::TAG, t!("conexion.nombre_ejemplo"), &mut c.name));
            let mut port = if c.port == 0 { String::new() } else { c.port.to_string() };
            let port_hint = match c.kind {
                Kind::Smb => "445",
                Kind::WebDav => "443",
                Kind::Sftp => "22",
            };
            ui.horizontal_top(|ui| {
                design::labeled(ui, &t, t!("conexion.servidor"), full - port_w - sp::S, |ui| field(ui, "host", egui_phosphor::regular::GLOBE, "nas.local / nube.ejemplo.com", &mut c.host));
                design::labeled(ui, &t, t!("conexion.puerto"), port_w, |ui| {
                    let f = super::widgets::Field { no_clear: true, ..super::widgets::Field::new(("conn", "port"), egui_phosphor::regular::HASH, port_hint) };
                    super::widgets::field(ui, &t, &mut port, f);
                });
            });
            c.port = port.trim().parse().unwrap_or(0);
            let path_hint = match c.kind {
                Kind::Smb => "compartida\\fotos",
                Kind::WebDav => "/remote.php/dav/files/usuario",
                Kind::Sftp => "/home/usuario",
            };
            design::labeled(ui, &t, t!("conexion.carpeta"), full, |ui| field(ui, "path", egui_phosphor::regular::FOLDER, path_hint, &mut c.path));
            ui.horizontal_top(|ui| {
                design::labeled(ui, &t, t!("conexion.usuario"), half, |ui| field(ui, "user", egui_phosphor::regular::USER, "", &mut c.user));
                design::labeled(ui, &t, t!("conexion.contrasena"), half, |ui| {
                    let f = super::widgets::Field { password: true, no_clear: true, ..super::widgets::Field::new(("conn", "password"), egui_phosphor::regular::LOCK_SIMPLE, t!("conexion.contrasena_vacia")) };
                    super::widgets::field(ui, &t, &mut pw, f);
                });
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = sp::L;
                if c.kind == Kind::WebDav {
                    design::checkbox(ui, &t, &mut c.secure, "HTTPS");
                }
                design::checkbox(ui, &t, &mut remember, t!("conexion.recordar"));
            });
            ui.spacing_mut().item_spacing = vec2(sp::S, sp::XS);
            if c.kind == Kind::Sftp && !fsx::remote::sshfs_installed() {
                design::status_line(ui, &t, design::Tone::Warn, "", t!("remoto.falta_sshfs"));
                if design::link(ui, &t, "SSHFS-Win (github.com/winfsp/sshfs-win)").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab("https://github.com/winfsp/sshfs-win/releases"));
                }
            } else if c.kind == Kind::WebDav {
                design::dialog_help(ui, &t, t!("conexion.webdav_nota"));
            }
            if !err.is_empty() {
                design::status_line(ui, &t, design::Tone::Danger, "", &err);
            }
            // A dónde va a quedar (la ruta UNC).
            design::meta_row_path(ui, &t, t!("conexion.quedara_en"), &c.unc());
            let ok = !c.host.trim().is_empty();
            design::dialog_footer(ui, |_| {}, |ui| {
                if design::button(ui, &t, design::Kind::Primary, egui_phosphor::regular::PLUGS_CONNECTED, t!("conexion.guardar_conectar"), ok).clicked() {
                    save = true;
                    go = true;
                }
                if design::button(ui, &t, design::Kind::Secondary, "", t!("conexion.guardar"), ok).clicked() {
                    save = true;
                }
                if design::button(ui, &t, design::Kind::Ghost, "", t!("comun.cancelar"), true).clicked() {
                    close = true;
                }
            });
        });
        if modal.should_close() {
            close = true;
        }
        if save {
            let i = match idx {
                Some(i) if i < self.cfg.connections.len() => {
                    self.cfg.connections[i] = c.clone();
                    i
                }
                _ => {
                    self.cfg.connections.push(c.clone());
                    self.cfg.connections.len() - 1
                }
            };
            self.save_cfg();
            if go {
                self.connect(ctx, i, c, (!pw.is_empty()).then_some(pw), remember);
            }
            return;
        }
        if !close {
            self.conn_form = Some((idx, c, pw, remember, err));
        }
    }

    /// Si la pestaña muestra una colección, se vuelve a buscar (cambió lo que tiene).
    fn refresh_collection_tab(&mut self) {
        for tab in self.tabs.iter_mut() {
            if fsx::collections::query_name(&tab.search.text).is_some() {
                tab.search.sent = None;
            }
        }
    }

    /// Reemplaza las pestañas por las de un espacio de trabajo.
    fn open_workspace(&mut self, w: &super::config::Workspace) {
        let home = self.places.first().map(|p| p.path.clone()).unwrap_or_else(|| "C:\\".into());
        let mut tabs: Vec<Tab> = Vec::new();
        let mut pane = [0usize; 4];
        for (p, (list, active)) in [(&w.tabs, w.active_tab), (&w.tabs_right, w.active_right)].into_iter().enumerate() {
            let first = tabs.len();
            for path in list {
                if fsx::probe_dir(path, 250) != Some(false) {
                    let mut t = Tab::new(self.next_id, path);
                    t.pane = p as u8;
                    tabs.push(t);
                    self.next_id += 1;
                }
            }
            if tabs.len() == first {
                let mut t = Tab::new(self.next_id, &home);
                t.pane = p as u8;
                tabs.push(t);
                self.next_id += 1;
            }
            pane[p] = first + active.min(tabs.len() - first - 1);
        }
        self.rename = None;
        self.menu = None;
        self.tabs = tabs;
        self.pane = pane;
        self.cur = pane[0];
        self.focus = 0;
        self.cfg.split = w.split;
        self.cfg.quad = false;
        self.normalize_tab_order();
        self.save_cfg();
    }

    /// Registra la carpeta actual en las recientes (para "ir a" desde la paleta).
    fn track_recent(&mut self) {
        let tab = &self.tabs[self.cur];
        if tab.tool.is_some() || tab.search.active() {
            return;
        }
        let p = tab.path().to_string();
        if p == self.last_dir || p.is_empty() {
            return;
        }
        self.last_dir = p.clone();
        let r = &mut self.cfg.recent_dirs;
        r.retain(|d| !d.eq_ignore_ascii_case(&p));
        r.insert(0, p);
        r.truncate(60);
    }

    /// Atajos propios (Ctrl+K → "Asignar atajo"), también en secuencia ("Ctrl+K D"): si lo
    /// apretado hasta ahora empieza un atajo, la tecla se queda para él.
    fn user_shortcuts(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        if self.cfg.shortcuts.is_empty() {
            return;
        }
        let now = ctx.input(|i| i.time);
        if now - self.key_seq.1 > 1.2 {
            self.key_seq.0.clear();
        }
        // Escribiendo (búsqueda, barra de ruta, renombrar), una tecla sin Ctrl ni Alt es texto:
        // un atajo "D" o "Supr" no puede robarla. Las teclas F siguen valiendo.
        let typing = ctx.egui_wants_keyboard_input() || self.rename.is_some();
        let pressed: Vec<(Key, Modifiers)> = ctx.input(|i| i.events.iter().filter_map(|e| if let egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } = e { Some((*key, *modifiers)) } else { None }).collect());
        for (k, m) in pressed {
            if typing && !m.ctrl && !m.alt && !matches!(k, Key::F1 | Key::F2 | Key::F3 | Key::F4 | Key::F5 | Key::F6 | Key::F7 | Key::F8 | Key::F9 | Key::F10 | Key::F11 | Key::F12) {
                continue;
            }
            let mut seq = self.key_seq.0.clone();
            seq.push(super::commands::chord(k, m));
            let typed = seq.join(" ");
            let exact = self.cfg.shortcuts.iter().find(|(keys, _)| *keys == typed).map(|(_, id)| id.clone());
            let prefix = self.cfg.shortcuts.iter().any(|(keys, _)| keys.starts_with(&format!("{typed} ")));
            if exact.is_none() && !prefix {
                self.key_seq.0.clear();
                continue;
            }
            // La tecla es del atajo: que no la use nada más.
            ctx.input_mut(|i| i.consume_key(m, k));
            if let Some(id) = exact {
                self.key_seq.0.clear();
                if let Some(c) = super::commands::ALL.iter().find(|c| c.id == id) {
                    let t = self.target();
                    if c.id == "save_workspace" || c.id == "add_alias" || c.id == "assign_shortcut" {
                        actions.push(Action::OpenPalette);
                    } else if super::commands::available(c, &t) {
                        actions.push(Action::Command(c.id, t));
                    }
                }
            } else {
                self.key_seq = (seq, now);
            }
        }
    }

    /// Con la selección quieta un momento, el menú de Windows (las opciones de otras apps) se lee
    /// por adelantado: al hacer clic derecho ya está completo, sin que aparezcan opciones de golpe.
    fn prefetch_menu(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.shell_menus else { return };
        if self.menu.is_some() {
            return;
        }
        let tab = &self.tabs[self.cur];
        let paths = if tab.search.active() || tab.tool.is_some() { Vec::new() } else { tab.selected_paths() };
        let now = ctx.input(|i| i.time);
        if paths != self.menu_prefetch.0 {
            self.menu_prefetch = (paths, now, false);
            if !self.menu_prefetch.0.is_empty() {
                ctx.request_repaint_after(std::time::Duration::from_millis(260));
            }
            return;
        }
        let (paths, since, sent) = &mut self.menu_prefetch;
        if *sent || paths.is_empty() || now - *since < 0.25 {
            return;
        }
        *sent = true;
        if paths.iter().any(|p| fsx::is_remote(p) || fsx::archive::is_inside(p)) || s.get(paths, false).is_some() {
            return;
        }
        s.build(paths.clone(), false, false);
    }

    /// "Continuar como administrador": repite solo la operación que Windows negó.
    fn admin_dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let Some((why, op)) = self.admin.clone() else { return };
        let mut close = false;
        let mut go = false;
        let modal = design::dialog(ctx, &t, "admin-op", DialogW::S, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::SHIELD_CHECK, design::Tone::Warn, t!("app.hace_falta_permiso_administrador"), None);
            ui.add_space(sp::L);
            design::dialog_body(ui, &t, why.as_str());
            ui.add_space(sp::S);
            // La operación, en una tarjeta: es lo que se va a repetir.
            design::card_frame(&t).inner_margin(egui::Margin::symmetric(sp::M as i8, sp::S as i8)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add(egui::Label::new(egui::RichText::new(op.describe()).font(text::body()).color(t.text)).wrap());
            });
            ui.add_space(sp::S);
            design::dialog_help(ui, &t, t!("app.windows_va_pedir_permiso_hara"));
            design::dialog_footer(ui, |_| {}, |ui| {
                if design::button(ui, &t, design::Kind::Primary, egui_phosphor::regular::SHIELD_CHECK, t!("app.continuar_como_administrador"), true).clicked() {
                    go = true;
                }
                if design::button(ui, &t, design::Kind::Secondary, "", t!("comun.cancelar"), true).clicked() {
                    close = true;
                }
            });
        });
        if modal.should_close() {
            close = true;
        }
        if go {
            close = true;
            let (mgr, result) = (self.mgr.clone(), self.service_result.clone());
            std::thread::spawn(move || {
                let msg = match crate::admin::run_elevated(&op) {
                    Ok(()) => t!("app.listo_como_administrador").to_string(),
                    Err(e) => tf!("app.no_pudo", error = e),
                };
                mgr.dirty.lock().extend(op.touched_dirs().iter().map(|d| d.to_lowercase()));
                *result.lock() = Some(msg);
                mgr.wake_ui();
            });
        }
        if close {
            self.admin = None;
        }
    }

    /// Cambia el idioma al momento (None: el de Windows) y lo recuerda.
    fn set_language(&mut self, code: Option<String>) {
        crate::i18n::init(code.as_deref());
        self.cfg.lang = code;
        self.save_cfg();
        // Lo que se armó con el idioma anterior.
        self.places = fsx::known_places();
    }

    /// Activar o desactivar Rayo como explorador predeterminado, explicando qué cambia.
    fn default_dialog(&mut self, ctx: &egui::Context) {
        let t = self.t;
        let on = self.cfg.default_explorer;
        let mut autostart = self.default_dlg.unwrap_or(true);
        let mut close = false;
        let mut apply = false;
        let ask_autostart = !on && !self.cfg.start_with_windows;
        let modal = design::dialog(ctx, &t, "default-explorer", DialogW::M, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::FOLDER_OPEN, design::Tone::Accent, if on { t!("app.rayo_tu_explorador_predeterminado") } else { t!("app.usar_rayo_como_explorador_predeterminado") }, None);
            ui.add_space(sp::L);
            // Lo que cambia (marca en acento) y lo que no (raya tenue).
            let line = |ui: &mut Ui, glyph: &str, color: egui::Color32, s: &str| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = sp::S;
                    ui.label(egui::RichText::new(glyph).font(design::icon_font(icon::M)).color(color));
                    design::dialog_body(ui, &t, s);
                });
            };
            if on {
                design::dialog_body(ui, &t, t!("app.volver_explorador_windows_todo_queda"));
            } else {
                ui.label(egui::RichText::new(t!("app.abriran_rayo")).font(text::body()).color(t.text));
                ui.add_space(sp::XS);
                line(ui, egui_phosphor::regular::CHECK, t.accent, t!("app.carpetas_unidades_archivos_zip_abras"));
                line(ui, egui_phosphor::regular::CHECK, t.accent, t!("app.mostrar_carpeta_navegador_abrir_ubicacio"));
                line(ui, egui_phosphor::regular::MINUS, t.faint, t!("app.siguen_explorador_panel_control_papelera"));
                ui.add_space(sp::M);
                design::dialog_help(ui, &t, t!("app.solo_cambia_tu_usuario_no"));
            }
            design::dialog_footer(
                ui,
                |ui| {
                    if ask_autostart {
                        // El porqué (para «Mostrar en carpeta» desde el primer momento), en el tooltip.
                        let r = design::checkbox(ui, &t, &mut autostart, t!("app.iniciar_rayo_windows"));
                        design::tip(r, &t, t!("app.iniciar_rayo_windows_oculto_mostrar"));
                    }
                },
                |ui| {
                    if design::button(ui, &t, design::Kind::Primary, "", if on { t!("app.volver_explorador_windows") } else { t!("app.activar") }, true).clicked() {
                        apply = true;
                    }
                    if design::button(ui, &t, design::Kind::Secondary, "", t!("comun.cancelar"), true).clicked() {
                        close = true;
                    }
                },
            );
        });
        if modal.should_close() {
            close = true;
        }
        self.default_dlg = Some(autostart);
        if apply {
            close = true;
            let r = if on { crate::integration::disable(&crate::integration::REAL) } else { crate::integration::enable(&crate::integration::REAL) };
            match r {
                Ok(()) => {
                    self.cfg.default_explorer = !on;
                    crate::integration::watch(!on);
                    if !on {
                        // El vigía necesita que Rayo siga vivo al cerrar la ventana.
                        self.cfg.stay_resident = true;
                        if autostart && !self.cfg.start_with_windows && crate::instance::set_autostart(true).is_ok() {
                            self.cfg.start_with_windows = true;
                        }
                    }
                    self.save_cfg();
                    self.toast(ctx, if on { t!("app.listo_carpetas_vuelven_abrirse_explorado") } else { t!("app.listo_rayo_tu_explorador_predeterminado") });
                }
                Err(e) => {
                    // Si falló a mitad de camino, deshacer lo que se haya escrito.
                    if !on {
                        let _ = crate::integration::disable(&crate::integration::REAL);
                    }
                    self.toast_err(ctx, tf!("app.no_pudo_cambiar", error = e));
                }
            }
        }
        if close {
            self.default_dlg = None;
        }
    }

    /// Historial de búsquedas: se guarda lo que quedó escrito un momento (lo que se
    /// buscó de verdad, no cada letra). Si se siguió escribiendo lo mismo, reemplaza a la anterior.
    fn track_search_history(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        let s = &mut self.tabs[self.cur].search;
        let text = s.text.trim().to_string();
        if text != s.hist_seen {
            if text.is_empty() {
                s.hist_recorded.clear();
            }
            s.hist_seen = text;
            s.hist_since = now;
            return;
        }
        if text.chars().count() < 2 || text.to_lowercase().starts_with("recientes:") || fsx::tags::query_color(&text).is_some() || s.hist_recorded == text {
            return;
        }
        let waited = now - s.hist_since;
        if waited < 1.5 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(1.55 - waited));
            return;
        }
        let prev = std::mem::replace(&mut s.hist_recorded, text.clone());
        let h = &mut self.cfg.search_history;
        let (tl, pl) = (text.to_lowercase(), prev.to_lowercase());
        if !prev.is_empty() && h.first().is_some_and(|f| *f == prev) && (tl.starts_with(&pl) || pl.starts_with(&tl)) {
            h.remove(0);
        }
        h.retain(|q| !q.eq_ignore_ascii_case(&text));
        h.insert(0, text);
        h.truncate(25);
        self.save_cfg();
    }

    /// Arrastrar hacia otra app: Windows se encarga hasta que se suelta.
    fn run_drag_out(&mut self, ctx: &egui::Context) {
        let Some(paths) = self.drag_out.take() else { return };
        let Some(h) = self.hwnd else { return };
        // Desde un comprimido se arrastran copias temporales.
        let paths: Vec<String> = paths.iter().map(|p| if fsx::archive::is_inside(p) { fsx::archive::materialize(p).unwrap_or_default() } else { p.clone() }).filter(|p| !p.is_empty()).collect();
        shell::drag_out(h, &paths);
        // El botón se soltó dentro del arrastre de Windows: avisarle a la ventana para que egui lo sepa.
        let (x, y) = shell::cursor_pos();
        let mut p = windows::Win32::Foundation::POINT { x, y };
        unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_LBUTTONUP};
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(h, &mut p);
            let lp = ((p.y as u32 & 0xFFFF) << 16) | (p.x as u32 & 0xFFFF);
            let _ = PostMessageW(Some(h), WM_LBUTTONUP, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(lp as isize));
        }
        // El destino pudo mover los archivos: recargar sus carpetas.
        self.mgr.dirty.lock().extend(paths.iter().filter_map(|p| fsx::parent_of(p)).map(|d| d.to_lowercase()));
        self.mgr.wake_ui();
        ctx.request_repaint();
    }

    /// Ctrl+Z: revierte la última operación.
    fn undo(&mut self, ctx: &egui::Context) {
        let Some(u) = self.undo.pop() else {
            self.toast(ctx, t!("app.no_hay_nada_deshacer"));
            return;
        };
        let reload_parents = |mgr: &Arc<IndexManager>, paths: &[String]| {
            mgr.dirty.lock().extend(paths.iter().filter_map(|p| fsx::parent_of(p)).map(|d| d.to_lowercase()));
            mgr.wake_ui();
        };
        match u {
            Undo::Rename { dir, old, new } => {
                // `old` y `new` pueden ser "sub\nombre" (vista plana o de árbol): se renombra solo el nombre.
                let cur = fsx::join(&dir, &new);
                match shell::rename(&cur, &fsx::file_name(&old)) {
                    Ok(back) => {
                        self.dirs.reload(&dir);
                        self.retarget_cols(&cur, &back);
                        self.toast(ctx, tf!("app.deshecho_vuelve_llamarse", nuevo = new, viejo = old));
                    }
                    Err(e) => self.toast_err(ctx, tf!("app.no_pudo_deshacer", error = e)),
                }
            }
            Undo::Batch { dir, pairs } => {
                let plan: Vec<fsx::rename::Planned> = pairs.iter().map(|(o, n)| fsx::rename::Planned { old: n.clone(), new: o.clone(), problem: None }).collect();
                let (done, errors) = fsx::rename::apply(&dir, &plan);
                self.dirs.reload(&dir);
                match errors.first() {
                    None => self.toast(ctx, tf!("app.deshecho_nombres_restaurados", n = done.len())),
                    Some(e) => self.toast_err(ctx, tf!("app.no_pudieron_restaurar", n = errors.len(), error = e)),
                }
            }
            Undo::Recycle(paths, since) => {
                self.toast(ctx, t!("app.sacando_papelera"));
                let (mgr, result) = (self.mgr.clone(), self.service_result.clone());
                std::thread::spawn(move || {
                    let n = shell::restore_from_recycle_bin(&paths, since);
                    *result.lock() = Some(if n == 0 { t!("app.no_encontro_papelera").to_string() } else { tp!(n, "app.deshecho_restaurados") });
                    reload_parents(&mgr, &paths);
                });
            }
            Undo::Copied(paths) => {
                let n = paths.len();
                let mgr = self.mgr.clone();
                let p2 = paths.clone();
                shell::file_op(FileOp::Recycle, paths, None, move |_| reload_parents(&mgr, &p2));
                self.toast(ctx, tp!(n, "app.deshecho_copias_papelera"));
            }
            Undo::Moved(pairs) => {
                let n = pairs.len();
                self.xfer.enqueue_moves(pairs.into_iter().map(|(from, to)| (to, from)).collect());
                self.toast(ctx, tp!(n, "app.deshaciendo_devolviendo"));
            }
            Undo::NewFolder(p) => {
                let empty = std::fs::read_dir(fsx::long_path(&p)).map(|mut d| d.next().is_none()).unwrap_or(false);
                if empty {
                    let mgr = self.mgr.clone();
                    let p2 = vec![p.clone()];
                    shell::file_op(FileOp::Recycle, vec![p], None, move |_| reload_parents(&mgr, &p2));
                    self.toast(ctx, t!("app.deshecho_carpeta_nueva_eliminada"));
                } else {
                    self.toast(ctx, t!("app.carpeta_nueva_ya_tiene_archivos"));
                }
            }
        }
    }

    /// Vista y orden de cada pestaña visible: al entrar a una carpeta se usa lo que se
    /// eligió para ella (o lo predeterminado). La configuración refleja la pestaña enfocada.
    fn resolve_views(&mut self) {
        for p in 0..self.panes() {
            let ti = self.pane[p];
            let tab = &self.tabs[ti];
            if tab.view.is_some() && tab.view_seq == tab.nav_seq {
                continue;
            }
            let key = tab.path().to_lowercase();
            let mut v = self.cfg.folder_views.iter().rev().find(|(k, _)| *k == key).map(|x| x.1).unwrap_or(self.cfg.default_view);
            if tab.flat && v.view == ViewMode::Columns {
                v.view = ViewMode::Details;
            }
            let tab = &mut self.tabs[ti];
            tab.view = Some(v);
            tab.view_seq = tab.nav_seq;
        }
        if let Some(v) = self.tabs[self.cur].view {
            self.cfg.view = v.view;
            self.cfg.sort = v.sort;
            self.cfg.sort_desc = v.desc;
        }
    }

    /// La vista y el orden actuales quedan recordados para la carpeta de la pestaña.
    fn remember_view(&mut self) {
        let v = super::config::FolderView { view: self.cfg.view, sort: self.cfg.sort, desc: self.cfg.sort_desc };
        let tab = &mut self.tabs[self.cur];
        tab.view = Some(v);
        tab.view_seq = tab.nav_seq;
        if tab.tool.is_some() || tab.search.active() {
            return;
        }
        let key = tab.path().to_lowercase();
        let list = &mut self.cfg.folder_views;
        list.retain(|(k, _)| *k != key);
        if v != self.cfg.default_view {
            list.push((key, v));
        }
        if list.len() > 3000 {
            list.drain(..list.len() - 3000);
        }
    }

    /// "Seleccionar por patrón": `*.jpg; *.png`, o un texto (lo que lo contenga).
    fn pattern_dialog(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let t = self.t;
        let (ci, _, list) = self.active_list();
        let Some((pat, add, first)) = self.pattern.as_mut() else { return };
        let pats: Vec<Vec<u8>> = pat.split([';', ',']).map(|p| crate::index::store::search_key(p.trim()).into_bytes()).filter(|p| !p.is_empty()).collect();
        let matches = |name: &str| {
            let n = crate::index::store::search_key(name).into_bytes();
            pats.iter().any(|p| {
                if p.contains(&b'*') || p.contains(&b'?') {
                    crate::index::search::glob_match(p, &n)
                } else {
                    memchr::memmem::find(&n, p).is_some()
                }
            })
        };
        let hits: Vec<String> = list.iter().filter(|e| matches(&e.name)).map(|e| e.name.clone()).collect();
        let mut close = false;
        let mut apply = false;
        let modal = design::dialog(ctx, &t, "select-pattern", DialogW::S, |ui| {
            design::dialog_header(ui, &t, egui_phosphor::regular::ASTERISK, design::Tone::Accent, t!("app.seleccionar_patron"), None);
            ui.add_space(sp::L);
            let mut f = super::widgets::Field::new("patron", egui_phosphor::regular::ASTERISK, t!("app.jpg_png_texto"));
            f.tone = if !pats.is_empty() && hits.is_empty() { super::widgets::Tone::Bad } else { super::widgets::Tone::Normal };
            let r = super::widgets::field(ui, &t, pat, f).edit;
            if *first {
                r.request_focus();
                *first = false;
            }
            ui.add_space(sp::XS);
            if pats.is_empty() {
                design::dialog_help(ui, &t, t!("app.usa_cualquier_texto_letra_separa"));
            } else if hits.is_empty() {
                design::status_line(ui, &t, design::Tone::Danger, "", t!("app.ninguno_coincide"));
            } else {
                // Cuántos coinciden (en 440 no entra junto a la casilla del pie).
                let n = if hits.len() == 1 { t!("app.1_coincide").to_string() } else { tf!("app.coinciden", n = hits.len()) };
                ui.label(egui::RichText::new(n).font(text::small()).color(t.dim));
            }
            design::dialog_footer(
                ui,
                |ui| {
                    design::checkbox(ui, &t, add, t!("app.sumar_ya_seleccionado"));
                },
                |ui| {
                    if design::button(ui, &t, design::Kind::Primary, "", t!("app.seleccionar"), !hits.is_empty()).clicked() || (!hits.is_empty() && ui.input(|i| i.key_pressed(Key::Enter))) {
                        apply = true;
                    }
                    if design::button(ui, &t, design::Kind::Secondary, "", t!("comun.cancelar"), true).clicked() {
                        close = true;
                    }
                },
            );
        });
        if apply {
            let mut names = hits;
            if *add {
                for n in self.tabs[self.cur].active_col().selected() {
                    if !names.contains(&n) {
                        names.push(n);
                    }
                }
            }
            actions.push(Action::SetSelection { col: ci, names });
            close = true;
        }
        if close || modal.should_close() {
            self.pattern = None;
        }
    }

    /// Cerrar la ventana sin salir: se oculta, guarda todo y libera memoria. Volver a
    /// abrir Rayo (acceso directo, Win+R, el ícono de la bandeja) la muestra al instante.
    fn go_background(&mut self) {
        self.save_cfg();
        // La Vista rápida se va con la ventana (y se calla).
        self.ql.close();
        if let Some(p) = &self.player {
            p.close();
        }
        self.palette.open = false;
        self.rename = None;
        self.batch = None;
        self.tex.clear();
        if let Some(h) = self.hwnd {
            super::win::hide(h);
        }
        crate::instance::set_tray(true);
        let mgr = self.mgr.clone();
        std::thread::spawn(move || {
            mgr.save_all();
            std::thread::sleep(std::time::Duration::from_millis(400));
            super::win::trim_memory();
        });
    }

    /// Antes del primer cuadro: pedir las carpetas visibles y esperar un momento la
    /// activa, para que la ventana aparezca ya con su contenido.
    fn warm_start(&mut self) {
        for p in 0..self.panes() {
            let paths: Vec<String> = self.tabs[self.pane[p]].cols.iter().map(|c| c.path.clone()).collect();
            for path in paths {
                self.dirs.request(&path);
            }
        }
        let active = self.tabs[self.cur].active_col().path.clone();
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_millis(40) {
            self.dirs.poll();
            if self.dirs.state(&active).is_some_and(|s| !s.loading) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Abre una herramienta en una pestaña nueva del panel enfocado.
    fn open_tool(&mut self, ctx: &egui::Context, dir: String, tool: super::tools::Tool) {
        self.apply(ctx, Action::NewTab(Some(dir)));
        self.tabs[self.cur].tool = Some(Box::new(tool));
    }

    /// Renombrado en lote: lo seleccionado (si son 2 o más) o todos los archivos de la carpeta.
    fn open_batch(&mut self, ctx: &egui::Context, t: &super::commands::Target) {
        let dir = t.dir.clone();
        if self.read_only(ctx, &dir) {
            return;
        }
        let list = self.view_of(&dir);
        let sel: std::collections::HashSet<String> =
            t.paths.iter().filter(|p| fsx::parent_of(p).is_some_and(|d| d.eq_ignore_ascii_case(&dir))).map(|p| fsx::file_name(p)).collect();
        let files: Vec<(String, u32)> = if sel.len() >= 2 {
            list.iter().filter(|e| sel.contains(&e.name)).map(|e| (e.name.clone(), e.mtime)).collect()
        } else {
            list.iter().filter(|e| !e.is_dir).map(|e| (e.name.clone(), e.mtime)).collect()
        };
        if files.is_empty() {
            self.toast(ctx, t!("app.no_hay_archivos_renombrar_aqui"));
            return;
        }
        // Todos los nombres de la carpeta (también los ocultos) para no pisar nada.
        let existing = match self.dirs.state(&dir).and_then(|s| s.raw.clone()) {
            Some(raw) => raw.iter().map(|e| e.name.to_lowercase()).collect(),
            None => fsx::list_dir(&dir).map(|l| l.into_iter().map(|e| e.lower).collect()).unwrap_or_default(),
        };
        self.batch = Some(super::tools::BatchRename::new(dir, files, existing));
    }

    /// F12: muestra el tiempo de CPU por cuadro y los cuadros por segundo.
    /// Mientras está visible repinta sin parar para poder medir.
    fn perf_overlay(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F12)) {
            self.perf = if self.perf.is_some() { None } else { Some(Default::default()) };
        }
        let Some(hist) = self.perf.as_mut() else { return };
        let now = ctx.input(|i| i.time);
        hist.push_back((now, frame.info().cpu_usage.unwrap_or(0.0) * 1000.0));
        while hist.front().is_some_and(|(t, _)| now - t > 1.0) {
            hist.pop_front();
        }
        let fps = hist.len();
        let worst = hist.iter().map(|h| h.1).fold(0.0f32, f32::max);
        let avg = hist.iter().map(|h| h.1).sum::<f32>() / fps.max(1) as f32;
        let t = self.t;
        egui::Area::new(Id::new("perf")).order(egui::Order::Tooltip).anchor(egui::Align2::RIGHT_TOP, vec2(-12.0, 92.0)).show(ctx, |ui| {
            design::popover_frame(&t).inner_margin(egui::Margin::same(sp::M as i8)).show(ui, |ui| {
                ui.label(egui::RichText::new(tf!("app.cuadros_s", fps = fps)).font(text::mono_l()).color(t.accent));
                ui.label(egui::RichText::new(tf!("app.cpu_cuadro_ms_peor_ms", promedio = format!("{:.2}", avg), peor = format!("{:.2}", worst))).font(text::mono()).color(t.text));
                ui.label(egui::RichText::new(tf!("app.presupuesto_144_hz_ms", ms = format!("{:.2}", 1000.0 / 144.0))).font(text::mono_s()).color(t.dim));
            });
        });
        ctx.request_repaint();
    }

    fn run_native_menu(&mut self, ctx: &egui::Context) {
        let Some((paths, pos, frames)) = self.pending_menu.take() else { return };
        // Dos cuadros: uno para cerrar el menú propio y otro para pintarlo cerrado.
        if frames < 2 {
            self.pending_menu = Some((paths, pos, frames + 1));
            ctx.request_repaint();
            return;
        }
        let Some(h) = self.hwnd else { return };
        let shift = ctx.input(|i| i.modifiers.shift);
        match shell::native_context_menu(h, &paths, pos, shift) {
            shell::MenuOutcome::Rename => {
                if let Some(p) = paths.first() {
                    if let Some(dir) = fsx::parent_of(p) {
                        self.apply(ctx, Action::StartRename(dir, fsx::file_name(p)));
                    }
                }
            }
            shell::MenuOutcome::Invoked => {
                for p in &paths {
                    if let Some(d) = fsx::parent_of(p) {
                        self.dirs.reload(&d);
                    }
                }
            }
            shell::MenuOutcome::None => {}
        }
    }

    // ------------------------------------------------------------ paneles

    /// Un panel: pestañas, barra (atrás, ruta, vistas, búsqueda) y contenido.
    fn render_pane(&mut self, ui: &mut Ui, p: usize, now: u32, actions: &mut Vec<Action>) {
        // El otro panel se dibuja con la vista y el orden de su propia pestaña.
        let saved = (self.cfg.view, self.cfg.sort, self.cfg.sort_desc);
        if let Some(v) = self.tabs[self.pane[p]].view.filter(|_| p != self.focus) {
            (self.cfg.view, self.cfg.sort, self.cfg.sort_desc) = (v.view, v.sort, v.desc);
        }
        self.render_pane_inner(ui, p, now, actions);
        (self.cfg.view, self.cfg.sort, self.cfg.sort_desc) = saved;
    }

    fn render_pane_inner(&mut self, ui: &mut Ui, p: usize, now: u32, actions: &mut Vec<Action>) {
        let t = self.t;
        let rect = ui.max_rect();
        let focused = p == self.focus;
        let ti = self.pane[p];

        let tabs_rect = egui::Rect::from_min_size(rect.min, vec2(rect.width(), chrome::TITLE_H));
        ui.painter().rect_filled(tabs_rect, egui::CornerRadius::ZERO, t.chrome);
        let mut tui = ui.new_child(egui::UiBuilder::new().max_rect(tabs_rect));
        let show = self.tabs_of(p);
        // El panel de la derecha (sin vista previa) tiene arriba los botones de la ventana.
        let rightmost = p == if self.cfg.split { 1 } else { 0 };
        let reserve = if rightmost && !self.cfg.show_preview { chrome::WINDOW_BUTTONS_W } else { 0.0 };
        let plus_end = chrome::tab_bar(&mut tui, chrome::TabBarIn { t: &t, tabs: &self.tabs, groups: &self.cfg.tab_groups, pane: p, show: &show, cur: ti, reserve }, actions);
        // Lo que sobra a la derecha de las pestañas es barra de título (arrastrar, doble clic).
        let free = egui::Rect::from_min_max(egui::pos2(plus_end + sp::XS, tabs_rect.top()), egui::pos2(tabs_rect.right() - reserve, tabs_rect.bottom()));
        if free.width() > 4.0 && p < 2 {
            self.caption.push(free);
        }

        let bar_h = if self.tabs[ti].tool.is_some() { 0.0 } else { h::TOOLBAR };
        let bar_rect = egui::Rect::from_min_size(egui::pos2(rect.left(), tabs_rect.bottom()), vec2(rect.width(), bar_h));
        let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(bar_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let search_id = Id::new(("search", self.tabs[ti].id));
        if bar_h > 0.0 {
            let target = self.target();
            let enabled: Vec<bool> = self.cfg.toolbar.iter().map(|id| super::commands::ALL.iter().find(|c| c.id == id).is_some_and(|c| super::commands::available(c, &target))).collect();
            chrome::toolbar(&mut bui, &t, &self.cfg, &mut self.tabs[ti], search_id, &enabled, &self.cfg.shortcuts, actions);
        }
        ui.painter().line_segment([bar_rect.left_bottom(), bar_rect.right_bottom()], egui::Stroke::new(stroke::HAIR, t.border));
        // Con dos paneles, una línea de acento marca el panel activo.
        if self.cfg.split && focused {
            ui.painter().line_segment([rect.left_top() + vec2(0.0, 1.0), rect.right_top() + vec2(0.0, 1.0)], egui::Stroke::new(stroke::MARK, t.accent));
        }

        let content = egui::Rect::from_min_max(egui::pos2(rect.left(), bar_rect.bottom() + 1.0), rect.max);
        let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content).layout(egui::Layout::top_down(egui::Align::Min)));
        cui.set_clip_rect(content);
        // Con el teclado en la terminal, la selección de la lista pasa a gris (un solo foco).
        self.pane_content(&mut cui, ti, focused && !self.term_focus, now, actions);
    }

    /// Contenido de una pestaña: resultados de búsqueda, columnas, detalles o cuadrícula.
    fn pane_content(&mut self, ui: &mut Ui, ti: usize, focused: bool, now: u32, actions: &mut Vec<Action>) {
        let t = self.t;
        let other = self.other_path();
        let App { dirs, tabs, cfg, rename, cut, mgr, tex, xfer, .. } = self;
        let tab = &mut tabs[ti];
        if let Some(tool) = tab.tool.as_mut() {
            let mut tcx = super::tools::ToolCx { t: &t, actions, xfer, mgr, other };
            tool.ui(ui, &mut tcx);
            return;
        }
        let groups: Vec<String> = cfg.groups.iter().map(|g| g.name.clone()).collect();
        // La lista desplegada (árbol) es de la vista de detalles.
        let tree_on = cfg.view == ViewMode::Details && !tab.flat && tab.cols.last().is_some_and(|c| !c.expanded.is_empty());
        let expanded = tab.cols.last().map(|c| c.expanded.clone()).unwrap_or_default();
        let mut cx = Cx { t: &t, now, actions, rename, cut, tab_id: tab.id, groups: &groups, space_bars: cfg.space_bars, split: cfg.split, pill: None, tree: tree_on.then_some(&expanded) };
        if tab.search.active() {
            let indexing = if !mgr.is_ready() {
                Some(t!("app.indice_esta_construyendo").to_string())
            } else if mgr.building() {
                Some(t!("app.actualizando_indice").to_string())
            } else {
                None
            };
            ui.add_space(sp::S);
            let query = tab.search.text.clone();
            let s = &mut tab.search;
            views::search_results(ui, &mut cx, s.results.as_ref(), &mut s.cursor, &mut s.scroll_to_cursor, indexing, &query, (s.sort, s.desc));
            return;
        }
        let (sort, desc, hidden) = (cfg.sort, cfg.sort_desc, cfg.show_hidden);
        // Filtro escrito sobre la carpeta enfocada (solo en la columna activa).
        let filter_key = crate::index::store::search_key(tab.filter.trim());
        let active_col = tab.active.min(tab.cols.len() - 1);
        let entries_of = |dirs: &mut DirCache, ci: usize, path: &str| -> Arc<Vec<FileEntry>> {
            let v = dirs.view(path, sort, desc, hidden);
            if filter_key.is_empty() || ci != active_col {
                v
            } else {
                Arc::new(v.iter().filter(|e| crate::index::store::search_key(&e.name).contains(&filter_key)).cloned().collect())
            }
        };
        let filter_bar = |ui: &mut Ui, tab: &mut Tab| {
            if tab.filter.is_empty() {
                return;
            }
            views::filter_chip(ui, &t, &tab.filter);
        };
        match cfg.view {
            ViewMode::Columns => {
                // Si la última columna tiene una carpeta enfocada, mostrar su contenido.
                if let Some(last) = tab.cols.last() {
                    if let Some(c) = last.cursor.clone() {
                        let v = dirs.view(&last.path, sort, desc, hidden);
                        let is_dir = v.iter().any(|e| e.name == c && e.is_dir);
                        tab.ensure_child_col(is_dir);
                    }
                }
                filter_bar(ui, tab);
                let w = cfg.col_width;
                // Al abrirse o cerrarse una columna, la vista se desliza hasta la nueva en vez de saltar.
                let hid = Id::new(("hcols-anim", tab.id));
                let n_cols = tab.cols.len();
                let target = (n_cols as f32 * w - ui.available_width()).max(0.0);
                let now_s = ui.input(|i| i.time);
                let mut hs: HScroll = ui.data(|d| d.get_temp(hid)).unwrap_or(HScroll { n: n_cols, offset: target, from: target, to: target, start: f64::MIN });
                if hs.n != n_cols && super::motion::on() {
                    hs = HScroll { n: n_cols, offset: hs.offset, from: hs.offset, to: target, start: now_s };
                }
                hs.n = n_cols;
                // Ya con la curva aplicada (y pide cuadros mientras dura).
                let k = super::motion::since(ui.ctx(), hs.start, dur::SLOW);
                let animating = k < 1.0;
                let mut area = egui::ScrollArea::horizontal().id_salt(("hcols", tab.id)).auto_shrink([false, false]).stick_to_right(!animating);
                if animating {
                    area = area.horizontal_scroll_offset(hs.from + (hs.to - hs.from) * k);
                }
                let out = area.show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let h = ui.available_height();
                        let n = tab.cols.len();
                        let active = tab.active.min(n - 1);
                        for ci in 0..n {
                            let path = tab.cols[ci].path.clone();
                            let entries = entries_of(dirs, ci, &path);
                            let st = dirs.state(&path);
                            let loading = st.is_some_and(|s| s.loading);
                            let error = st.and_then(|s| s.error.clone());
                            let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
                            // Una columna con contenido nuevo aparece con un fundido y un pequeño deslizamiento
                            // (cuando ya tiene algo que mostrar, no mientras dice "Cargando…").
                            // Si cambia muy seguido (una flecha mantenida), se reemplaza sin animar: nada de parpadeos.
                            let ready = !(entries.is_empty() && loading);
                            let lid = Id::new(("col-in", tab.id, ci));
                            let (mut shown, mut start, mut changed): (String, f64, f64) = ui.data(|d| d.get_temp(lid)).unwrap_or((path.clone(), f64::MIN, f64::MIN));
                            if shown != path && ready {
                                start = if now_s - changed < 0.25 { f64::MIN } else { now_s };
                                changed = now_s;
                                shown = path.clone();
                            }
                            ui.data_mut(|d| d.insert_temp(lid, (shown, start, changed)));
                            // La receta de entrada de contenido: 12 px y opacidad 0.3 a 1.
                            let a = super::motion::since(ui.ctx(), start, dur::SLOW);
                            let inner = rect.shrink2(vec2(0.0, sp::XS)).translate(vec2(sp::M * (1.0 - a), 0.0));
                            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
                            child.set_clip_rect(rect.intersect(ui.clip_rect()));
                            if a < 1.0 {
                                child.multiply_opacity(0.3 + 0.7 * a);
                            }
                            views::column(&mut child, &mut cx, ci, &mut tab.cols[ci], focused && ci == active, ColumnData { entries: &entries, loading, error: error.as_deref() });
                            ui.painter().line_segment([rect.right_top(), rect.right_bottom()], egui::Stroke::new(stroke::HAIR, t.border));
                        }
                    });
                });
                hs.offset = out.state.offset.x;
                ui.data_mut(|d| d.insert_temp(hid, hs));
            }
            ViewMode::Details | ViewMode::Grid => {
                let ci = tab.cols.len() - 1;
                tab.active = ci;
                let path = tab.cols[ci].path.clone();
                let key = if tab.flat { format!("{}{path}", fsx::FLAT_KEY) } else { path.clone() };
                let entries = if tree_on {
                    let v = dirs.tree(&path, &expanded, sort, desc, hidden);
                    if filter_key.is_empty() { v } else { Arc::new(v.iter().filter(|e| crate::index::store::search_key(&e.name).contains(&filter_key)).cloned().collect()) }
                } else {
                    entries_of(dirs, ci, &key)
                };
                let st = dirs.state(&key);
                if tab.flat {
                    views::flat_chip(ui, &t, entries.len(), st.is_some_and(|s| s.loading), cx.actions);
                }
                let loading = st.is_some_and(|s| s.loading);
                let error = st.and_then(|s| s.error.clone());
                filter_bar(ui, tab);
                let data = ColumnData { entries: &entries, loading, error: error.as_deref() };
                // Al cambiar de carpeta, su contenido entra deslizándose (desde la derecha al entrar,
                // desde la izquierda al subir) en cuanto tiene algo que mostrar.
                let ready = !(entries.is_empty() && loading);
                let (dx, opacity) = super::motion::nav(ui.ctx(), Id::new(("nav-in", tab.id)), &key, ready);
                let area = ui.available_rect_before_wrap();
                let mut moved = ui.new_child(egui::UiBuilder::new().max_rect(area.translate(vec2(dx, 0.0))).layout(egui::Layout::top_down(egui::Align::Min)));
                moved.set_clip_rect(area.intersect(ui.clip_rect()));
                if opacity < 1.0 {
                    moved.multiply_opacity(opacity);
                }
                if cfg.view == ViewMode::Grid {
                    views::grid(&mut moved, &mut cx, ci, &mut tab.cols[ci], focused, data, tex);
                } else {
                    views::details(&mut moved, &mut cx, ci, &mut tab.cols[ci], focused, data, (sort, desc));
                }
                ui.advance_cursor_after_rect(area);
            }
        }
    }

    // ------------------------------------------------------------ elemento enfocado

    fn focused_item(&mut self) -> Option<PreviewItem> {
        let tab = &self.tabs[self.cur];
        // Una herramienta (papelera, duplicados…) no tiene elemento enfocado: nada de lo de otra pestaña.
        if tab.tool.is_some() {
            return None;
        }
        if tab.search.active() {
            let row = tab.search.results.as_ref()?.row(tab.search.cursor)?;
            let path = row.path();
            let entry = FileEntry {
                lower: row.name.to_lowercase(),
                ext: row.ext.clone(),
                is_dir: row.is_dir,
                hidden: false,
                size: if row.is_dir { 0 } else { row.size },
                dir_size: if row.is_dir { Some(row.size) } else { None },
                mtime: row.mtime,
                ctime: 0,
                cloud: if !row.is_dir && fsx::is_online_only(&path) { fsx::Cloud::OnlineOnly } else { fsx::Cloud::None },
                link: false,
                name: row.name,
            };
            let children = if row.is_dir { self.dirs.state(&path).and_then(|s| s.raw.as_ref().map(|r| r.len())) } else { None };
            return Some(PreviewItem { path, real: None, entry, children });
        }
        let (dir, name) = tab.focused()?;
        let entry = self.entry_in(&dir, &name)?;
        let path = fsx::join(&dir, &name);
        let children = if entry.is_dir { self.dirs.state(&path).and_then(|s| s.raw.as_ref().map(|r| r.iter().filter(|e| self.cfg.show_hidden || !e.hidden).count())) } else { None };
        let real = if entry.is_dir { None } else { self.extracted_copy(&path, entry.size) };
        Some(PreviewItem { path, real, entry, children })
    }

    /// Copia temporal (en segundo plano) de un archivo de adentro de un comprimido, para verlo.
    fn extracted_copy(&mut self, path: &str, size: u64) -> Option<String> {
        if size > 64 << 20 || !fsx::archive::is_inside(path) {
            return None;
        }
        let mut m = self.extracted.lock();
        match m.get(path) {
            Some(Some(done)) => return done.clone(),
            Some(None) => return None,
            None => {}
        }
        m.insert(path.to_string(), None);
        drop(m);
        let (map, p, mgr) = (self.extracted.clone(), path.to_string(), self.mgr.clone());
        std::thread::spawn(move || {
            let r = fsx::archive::materialize(&p);
            map.lock().insert(p, Some(r));
            mgr.wake_ui();
        });
        None
    }

    fn text_for(&mut self, ctx: &egui::Context, item: Option<&PreviewItem>) -> Option<Arc<str>> {
        let item = item?;
        if !preview::wants_text(&item.entry) {
            return None;
        }
        if self.text_cache.as_ref().is_none_or(|(p, _)| p != item.source()) {
            let local = self.mgr.slot_for(item.source()).is_some();
            let txt = if !local {
                None
            } else {
                // Se lee en otro hilo: mientras tanto, vacío (el pozo del texto, sin pasar por el ícono).
                match preview::read_text_async(ctx, item.source(), 64 * 1024) {
                    Some(txt) => txt,
                    None => return Some(Arc::from("")),
                }
            };
            self.text_cache = Some((item.source().to_string(), txt));
        }
        self.text_cache.as_ref().and_then(|(_, t)| t.clone())
    }

    /// Texto para la Vista rápida: hasta `ql::TEXT_MAX` (el panel lee menos).
    fn ql_text_for(&mut self, ctx: &egui::Context, item: Option<&PreviewItem>) -> Option<Arc<str>> {
        let item = item?;
        if !preview::wants_text(&item.entry) {
            return None;
        }
        if self.ql_text.as_ref().is_none_or(|(p, _)| p != item.source()) {
            let local = self.mgr.slot_for(item.source()).is_some();
            let txt = if !local {
                None
            } else {
                // Se lee en otro hilo: mientras tanto, vacío (el pozo del texto, sin pasar por el ícono).
                match preview::read_text_async(ctx, item.source(), super::ql::TEXT_MAX) {
                    Some(txt) => txt,
                    None => return Some(Arc::from("")),
                }
            };
            self.ql_text = Some((item.source().to_string(), txt));
        }
        self.ql_text.as_ref().and_then(|(_, t)| t.clone())
    }

    /// Lo que recorre la Vista rápida con varios seleccionados (rutas en el orden de la lista;
    /// vacío si hay uno solo) y si es un resultado de búsqueda o de la vista plana.
    fn ql_group(&mut self) -> (Vec<String>, bool) {
        let tab = &self.tabs[self.cur];
        if tab.tool.is_some() {
            return (Vec::new(), false);
        }
        let from_search = tab.search.active() || tab.flat;
        let col = tab.active_col();
        if tab.search.active() || col.multi.len() < 2 {
            return (Vec::new(), from_search);
        }
        let (path, names) = (col.path.clone(), col.multi.clone());
        let list = self.view_of(&path);
        (list.iter().filter(|e| names.contains(&e.name)).map(|e| fsx::join(&path, &e.name)).collect(), from_search)
    }

    /// Lo que hace que Espacio muestre la foto nítida en el primer cuadro: se pide de antemano,
    /// sin urgencia, del tamaño de la Vista rápida (el último con que se abrió) la foto enfocada
    /// cuando el cursor lleva `DWELL_WARM` quieto en ella y, con la Vista rápida abierta, las
    /// vecinas de la que se ve (la anterior y las dos siguientes). Lo que deja de pedirse se
    /// olvida solo en la cola del cargador.
    fn warm_photos(&mut self, ctx: &egui::Context, focused: Option<String>, ql: Option<String>) {
        // El tamaño con que se pidió la última vez; antes de abrirla en esta sesión, una estimación
        // con el lugar donde se va a abrir (si no coincide, la Vista rápida usa igual lo
        // precalentado mientras pide la suya: ver `qlview::picture`).
        let known = ctx.data(|d| d.get_temp::<u32>(egui::Id::new(super::qlview::FIT_KEY_ID)));
        if known.is_none() && self.ql.open {
            // Recién abierta: todavía no dibujó la foto (y con ella su tamaño).
            return;
        }
        let key = known.unwrap_or_else(|| {
            let r = super::qlwin::placement(self.cfg.quicklook.rect, self.hwnd);
            let s = ctx.pixels_per_point();
            let margin = (2.0 * super::design::sp::L + 8.0) * s;
            fsx::thumbs::fit_key((r[2] as f32 - margin).max(64.0) as u32, (r[3] as f32 - (super::design::h::TOOLBAR + 2.0 * super::design::sp::L + 8.0) * s).max(64.0) as u32)
        });
        let now = ctx.input(|i| i.time);
        let photo = |p: &str| fsx::thumbs::is_image_ext(&fsx::ext_of(p)) && fsx::archive::split(p).is_none();
        let focused = focused.filter(|p| photo(p));
        if focused.as_deref() != Some(self.warm_focus.0.as_str()) {
            self.warm_focus = (focused.clone().unwrap_or_default(), now);
        }
        if let Some(f) = focused.filter(|_| !self.ql.open) {
            let left = self.warm_focus.1 + super::motion::DWELL_WARM - now;
            if left > 0.0 {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
            } else {
                self.tex.warm(&f, key);
            }
        }
        let Some(cur) = ql.filter(|_| self.ql.open) else { return };
        if self.warm_near.0 != cur {
            let near = match fsx::parent_of(&cur) {
                Some(dir) => {
                    let list = self.view_of(&dir);
                    // Las que están a una flecha: al lado y, en la cuadrícula, arriba y abajo.
                    let cols = if self.cfg.view == ViewMode::Grid { views::grid_columns(ctx, self.tabs[self.cur].id) } else { 1 };
                    let name = fsx::file_name(&cur);
                    match list.iter().position(|e| e.name == name) {
                        Some(i) => [i + 1, i.wrapping_sub(1), i + cols, i.wrapping_sub(cols), i + 2]
                            .into_iter()
                            .filter_map(|k| list.get(k))
                            .filter(|e| !e.is_dir && fsx::thumbs::is_image_ext(&e.ext))
                            .map(|e| fsx::join(&dir, &e.name))
                            .fold(Vec::new(), |mut v, p| {
                                if !v.contains(&p) {
                                    v.push(p);
                                }
                                v
                            }),
                        None => Vec::new(),
                    }
                }
                None => Vec::new(),
            };
            self.warm_near = (cur, near);
        }
        for p in self.warm_near.1.clone() {
            self.tex.warm(&p, key);
        }
    }

    /// Un elemento de la carpeta abierta, para la Vista rápida (el que se recorre de una
    /// selección múltiple).
    fn item_at(&mut self, path: &str) -> Option<PreviewItem> {
        let dir = self.tabs[self.cur].active_col().path.clone();
        let name = path.strip_prefix(dir.as_str()).map(|r| r.trim_start_matches('\\').to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| fsx::file_name(path));
        let entry = self.entry_in(&dir, &name)?;
        let children = if entry.is_dir { self.dirs.state(path).and_then(|s| s.raw.as_ref().map(|r| r.iter().filter(|e| self.cfg.show_hidden || !e.hidden).count())) } else { None };
        let real = if entry.is_dir { None } else { self.extracted_copy(path, entry.size) };
        Some(PreviewItem { path: path.to_string(), real, entry, children })
    }

    /// Barra de estado: (izquierda, git: rama y cambios, derecha, indexando).
    fn status(&mut self) -> (String, Option<(String, usize)>, String, bool) {
        let tab = &self.tabs[self.cur];
        let mut git = None;
        // En una herramienta, nada de la carpeta de otra pestaña: lo suyo (el resumen de duplicados).
        let left = if let Some(tool) = &tab.tool {
            tool.status().unwrap_or_default()
        } else if tab.search.active() {
            String::new()
        } else {
            let col = tab.active_col().clone();
            let list = self.view_of(&col.path);
            let mut s = tp!(list.len(), "comun.elementos_n", n = fsx::thousands(list.len()));
            let sel: std::collections::HashSet<String> = col.selected().into_iter().collect();
            if !sel.is_empty() {
                // Las carpetas fuera del índice (red, USB) se suman en segundo plano: mientras tanto,
                // lo sumado hasta ahora con "calculando…".
                let (mut size, mut counting) = (0u64, false);
                for e in list.iter().filter(|e| sel.contains(&e.name)) {
                    match e.display_size() {
                        Some(n) => size += n,
                        None if e.is_dir && sel.len() <= 20 => {
                            let d = fsx::dirsize::get(&fsx::join(&col.path, &e.name));
                            size += d.bytes;
                            counting |= !d.done;
                        }
                        None => {}
                    }
                }
                s.push_str(&format!("  ·  {}  ·  {}", tp!(sel.len(), "app.seleccionados"), fsx::human_size(size)));
                if counting {
                    s.push_str(&format!(" {}", t!("previa.calculando")));
                }
            }
            // En un repositorio de git: la rama y cuántos cambios hay (el glifo se pinta aparte:
            // la fuente mono no lo tiene).
            if let Some(repo) = fsx::git::root_of(&col.path).and_then(|r| fsx::git::repo(&r)) {
                git = Some((repo.branch.clone(), repo.files.len()));
            }
            s
        };
        let mut busy = false;
        let mut parts = Vec::new();
        let mut total = 0;
        for slot in &self.mgr.slots {
            let st = slot.state.lock();
            if st.building {
                busy = true;
                parts.push(tf!("app.indexando", letra = slot.letter, n = fsx::thousands(slot.progress.load(Ordering::Relaxed))));
            }
            total += st.entries;
        }
        let right = if busy {
            parts.join("  ")
        } else {
            let mode = self.mgr.mode();
            // Solo «USN»: el detalle (servicio / administrador) está en el tooltip de la barra.
            let how = if mode.starts_with("USN") { tf!("app.al_dia_por", modo = "USN") } else { t!("app.vigilando_cambios").to_string() };
            tf!("app.estado_archivos", n = fsx::thousands(total), como = how)
        };
        (left, git, right, busy)
    }
}

#[path = "capture_steps.rs"]
mod capture_steps;

impl eframe::App for App {
    /// Capturando: la entrada simulada (clics en menús, texto en campos; ver `capture`).
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        super::capture::inject(raw_input);
        // «Desplazar ventanas inactivas» apagado: la rueda sobre la Vista rápida llega aquí.
        super::ql::take_wheel(raw_input, self.ql.open);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        super::capture::tick(&ctx);
        for step in super::capture::due(&ctx) {
            self.capture_step(&ctx, &step);
        }
        self.dirs.frame += 1;
        if matches!(self.dirs.frame, 1 | 2 | 10 | 60 | 300) {
            crate::index::mem_log(&format!("ui: cuadro {}", self.dirs.frame));
        }
        // Tras mostrarse (al arrancar o al volver de segundo plano) se repinta unos cuadros
        // seguidos: si el primero no llega a la pantalla, la ventana no queda en blanco.
        if super::win::bursting() {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        if crate::instance::SHOWN_AGAIN.swap(false, Ordering::Relaxed) {
            // El ajuste de animaciones de Windows pudo cambiar mientras Rayo estaba en segundo plano.
            super::motion::init();
            // De vuelta de segundo plano: lo visible pudo cambiar.
            for p in 0..self.panes() {
                let paths: Vec<String> = self.tabs[self.pane[p]].cols.iter().map(|c| c.path.clone()).collect();
                for path in paths {
                    self.dirs.reload(&path);
                }
            }
        }
        // Cerrar la ventana: quedarse en segundo plano (salvo que se pida salir).
        if ctx.input(|i| i.viewport().close_requested()) && self.cfg.stay_resident && !crate::instance::quit_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.go_background();
        }
        let now = now_unix();
        let t = self.t;
        let mut actions: Vec<Action> = Vec::new();
        self.poll(&ctx);
        views::track_clicks(&ctx);
        // Rutas que pidió abrir otra instancia de Rayo.
        for p in crate::instance::take_requests() {
            if p.is_empty() {
                continue;
            }
            // Si esa carpeta ya está abierta en una pestaña, se va a ella (no se apilan pestañas iguales).
            // Un comprimido se abre por dentro, como una carpeta.
            // En la red, sin esperar a un servidor que no contesta: si no se sabe, se trata como carpeta.
            let is_dir = fsx::probe_dir(&p, 300).unwrap_or(true) || fsx::archive::split(&p).is_some();
            crate::diag::log(&format!("abrir en Rayo: «{p}» ({})", if is_dir { "carpeta" } else { "archivo: se marca" }));
            let dir = if is_dir { fsx::normalize(&p) } else { fsx::parent_of(&p).unwrap_or_default() };
            // Solo en un panel visible: una pestaña de un panel oculto no se puede mostrar.
            let panes = self.panes();
            match self.tabs.iter().position(|t| (t.pane as usize) < panes && t.tool.is_none() && t.search.text.is_empty() && t.path().eq_ignore_ascii_case(&dir)) {
                Some(i) => actions.push(Action::SwitchTab(i)),
                None => actions.push(Action::NewTab(Some(dir))),
            }
            if !is_dir {
                actions.push(Action::Reveal(p));
            }
        }
        // Clic derecho fuera de un menú abierto: cerrarlo para que se abra el nuevo.
        let right_press = ctx.input(|i| if i.pointer.secondary_pressed() { i.pointer.interact_pos() } else { None });
        if let Some(pos) = right_press {
            if egui::Popup::is_any_open(&ctx) && ctx.layer_id_at(pos).is_none_or(|l| l.order == egui::Order::Background) {
                egui::Popup::close_all(&ctx);
            }
        }
        // Un clic fuera de la terminal le quita el teclado (uno adentro se lo da al dibujarla).
        if let Some(pos) = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None }) {
            if !self.term_rect.contains(pos) {
                self.term_focus = false;
            }
        }
        // Un clic dentro de un panel lo enfoca (antes de procesar acciones y teclas).
        if self.cfg.split {
            let press = ctx.input(|i| if i.pointer.any_pressed() { i.pointer.interact_pos() } else { None });
            // Solo clics sobre los paneles mismos (no sobre diálogos, menús o la paleta encima).
            let press = press.filter(|&pos| ctx.layer_id_at(pos).is_none_or(|l| l.order == egui::Order::Background));
            if let Some(pos) = press {
                if let Some(p) = (0..self.panes()).find(|&p| self.pane_rects[p].contains(pos)) {
                    if p != self.focus {
                        self.set_focus(p);
                    }
                }
            }
        } else if self.focus != 0 {
            self.set_focus(0);
        }
        // Archivos arrastrados desde otra aplicación.
        let (ext_hovering, ext_dropped): (bool, Vec<String>) =
            ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().map(|f| f.path().to_string_lossy().into_owned()).collect()));
        if ext_hovering || !ext_dropped.is_empty() {
            let pos = self.cursor_in_window(&ctx);
            ctx.data_mut(|d| {
                let e = d.get_temp_mut_or_default::<views::ExternalDrag>(views::external_id());
                e.pos = pos;
                e.dropped.extend(ext_dropped);
            });
            if ext_hovering {
                ctx.request_repaint_after(std::time::Duration::from_millis(40));
            }
        }
        self.prune_missing();
        self.resolve_views();
        self.keys(&ctx, &mut actions);
        self.dispatch_search();

        let collection = fsx::collections::query_name(&self.tabs[self.cur].search.text).unwrap_or_default();
        // Qué marcar en la barra lateral: la carpeta de la pestaña, o Recientes / Papelera
        // (esas pestañas no son una carpeta: no se marca la carpeta desde donde se abrieron).
        let (current_path, special) = {
            let tab = &self.tabs[self.cur];
            if matches!(tab.tool.as_deref(), Some(super::tools::Tool::Recycle(_))) {
                (String::new(), "papelera")
            } else if tab.search.text.trim_start().to_lowercase().starts_with("recientes:") {
                (String::new(), "recientes")
            } else if let Some(c) = fsx::tags::query_color(&tab.search.text) {
                (String::new(), fsx::tags::COLORS[c].0)
            } else if tab.tool.is_some() || !collection.is_empty() {
                // Una colección se marca sola (no la carpeta desde donde se abrió).
                (String::new(), "")
            } else {
                (tab.path().to_string(), "")
            }
        };

        // Las zonas de barra de título se vuelven a juntar en cada cuadro.
        self.caption.clear();
        // ---- barra lateral
        Panel::left("sidebar")
            .resizable(true)
            .default_size(236.0)
            .size_range(180.0..=380.0)
            .show_separator_line(false)
            .frame(Frame::new().fill(t.sidebar))
            .show(ui, |ui| {
                // Arriba, la columna sigue hasta el borde de la ventana (con el nombre de la
                // app, como en Configuración de Windows); esa franja también es barra de título.
                let band = egui::Rect::from_min_size(ui.max_rect().min, vec2(ui.max_rect().width(), chrome::TITLE_H));
                chrome::app_title(ui, &t, band);
                self.caption.push(band);
                ui.add_space(chrome::TITLE_H);
                let drives = self.drives.lock().clone();
                chrome::sidebar(
                    ui,
                    chrome::SidebarIn { t: &t, cfg: &mut self.cfg, places: &self.places, drives: &drives, current: &current_path, special, group_edit: &mut self.group_edit, group_born: &mut self.group_born, collection: &collection, shelf: &self.shelf, clouds: &self.clouds },
                    &mut actions,
                );
                // Botones al pie: a 10 del borde, así el centro del ícono (x=24) queda alineado
                // con los íconos de las filas de la barra lateral.
                // Centrado en el pie que deja libre `chrome::sidebar`.
                let r = ui.max_rect();
                let br = egui::Rect::from_min_size(egui::pos2(r.left() + 10.0, r.bottom() - chrome::SIDEBAR_FOOT / 2.0 - h::CTL / 2.0), vec2(h::CTL, h::CTL));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(br));
                let icon = if t.dark { egui_phosphor::regular::SUN } else { egui_phosphor::regular::MOON };
                if chrome::icon_btn(&mut child, &t, icon, true, false, t!("app.cambiar_tema")).clicked() {
                    actions.push(Action::ToggleTheme);
                }
            });

        // ---- barra de estado
        let (left, git, right, busy) = self.status();
        let mode = self.mgr.mode();
        let jobs_now = self.xfer.snapshot();
        Panel::bottom("status").exact_size(h::HEAD).show_separator_line(false).frame(Frame::new().fill(t.chrome)).show(ui, |ui| {
            // Hairline arriba: separa la barra del contenido.
            let r = ui.max_rect();
            ui.painter().hline(r.x_range(), r.top() + stroke::HAIR / 2.0, egui::Stroke::new(stroke::HAIR, t.border));
            // Copias en curso: barra de progreso compacta (clic para ver la lista).
            if !jobs_now.is_empty() {
                let r = ui.max_rect();
                let area = egui::Rect::from_min_size(egui::pos2(r.center().x - 170.0, r.top() + sp::XXS), vec2(340.0, r.height() - 2.0 * sp::XXS));
                if chrome::transfer_chip(ui, &t, area, &jobs_now) {
                    self.show_transfers ^= true;
                }
            }
            chrome::status_bar(ui, &t, &left, &right, busy, &mode, &mut actions);
            if let Some((branch, changes)) = &git {
                git_status(ui, &t, &left, branch, *changes);
            }
        });
        let service_msg = self.service_result.lock().take();
        if let Some(msg) = service_msg {
            self.toast(&ctx, msg);
        }
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }

        // ---- vista previa
        let mut want_handler: Option<(String, egui::Rect)> = None;
        let item = self.focused_item();
        let text = self.text_for(&ctx, item.as_ref());
        if self.cfg.show_preview {
            let multi = {
                let tab = &self.tabs[self.cur];
                let col = tab.active_col();
                if !tab.search.active() && tab.tool.is_none() && col.multi.len() > 1 {
                    let path = col.path.clone();
                    let names = col.multi.clone();
                    let list = self.view_of(&path);
                    Some((names.len(), list.iter().filter(|e| names.contains(&e.name)).filter_map(|e| e.display_size()).sum()))
                } else {
                    None
                }
            };
            Panel::right("preview")
                .resizable(true)
                .default_size(300.0)
                .size_range(220.0..=560.0)
                .show_separator_line(false)
                .frame(Frame::new().fill(t.chrome))
                .show(ui, |ui| {
                    let r = ui.max_rect();
                    let band = egui::Rect::from_min_size(r.min, vec2(r.width(), chrome::TITLE_H));
                    ui.painter().line_segment([band.left_bottom(), r.left_bottom()], egui::Stroke::new(stroke::HAIR, t.border));
                    // Arriba, la franja de título (con los botones de la ventana a la derecha).
                    let free = egui::Rect::from_min_max(band.min, egui::pos2(band.right() - chrome::WINDOW_BUTTONS_W, band.bottom()));
                    if free.width() > 4.0 {
                        self.caption.push(free);
                    }
                    let body = egui::Rect::from_min_max(egui::pos2(r.left(), band.bottom()), r.max);
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(*ui.layout()));
                    want_handler = preview::preview_pane(&mut child, &t, item.as_ref(), multi, &mut self.tex, text.as_deref(), now, self.prevhost.as_ref(), &mut actions);
                });
        }

        // ---- contenido: uno o dos paneles, cada uno con sus pestañas y su barra
        egui::CentralPanel::default().frame(Frame::new().fill(t.bg)).show(ui, |ui| {
            let mut full = ui.max_rect();
            // Terminal integrada: abajo, con su barra (carpeta, ir a la actual, cerrar).
            if self.terminal.as_ref().is_some_and(|t| t.exited()) {
                self.terminal = None;
                self.term_focus = false;
            }
            self.term_rect = egui::Rect::NOTHING;
            if self.terminal.is_some() {
                let h = self.term_h.clamp(120.0, (full.height() - 200.0).max(120.0));
                let area = egui::Rect::from_min_max(egui::pos2(full.left(), full.bottom() - h), full.max);
                full.max.y = area.top() - 1.0;
                self.term_rect = area;
                // Borde de arriba: se arrastra para cambiar el alto.
                let edge = egui::Rect::from_min_max(egui::pos2(area.left(), area.top() - 3.0), egui::pos2(area.right(), area.top() + 3.0));
                let er = ui.interact(edge, Id::new("term-edge"), Sense::drag());
                if er.hovered() || er.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeVertical);
                }
                if er.dragged() {
                    self.term_h = (self.term_h - er.drag_delta().y).clamp(120.0, 900.0);
                }
                ui.painter().line_segment([area.left_top(), area.right_top()], egui::Stroke::new(stroke::HAIR, if self.term_focus { t.accent } else { t.border }));
                // Barra de la terminal: micro-etiqueta a la izquierda, botones mini a la derecha.
                let bar = egui::Rect::from_min_size(area.min + vec2(0.0, 1.0), vec2(area.width(), h::HEAD));
                ui.painter().rect_filled(bar, egui::CornerRadius::ZERO, t.chrome);
                let p = ui.painter();
                p.text(egui::pos2(bar.left() + sp::M + icon::M / 2.0, bar.center().y), egui::Align2::CENTER_CENTER, egui_phosphor::regular::TERMINAL_WINDOW, design::icon_font(icon::M), t.dim);
                design::micro(p, egui::pos2(bar.left() + sp::M + icon::M + sp::S, bar.center().y), egui::Align2::LEFT_CENTER, t!("app.terminal"), t.faint);
                let buttons = egui::Rect::from_min_max(egui::pos2(bar.right() - 2.0 * h::CHIP - 2.0 * sp::XS, bar.top()), egui::pos2(bar.right() - sp::XS, bar.bottom()));
                let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::right_to_left(egui::Align::Center)));
                bui.spacing_mut().item_spacing.x = sp::XS;
                if design::tip_keys(design::icon_button(&mut bui, &t, egui_phosphor::regular::X, design::IconBtn::mini()), &t, t!("app.cerrar_terminal"), "Ctrl `").clicked() {
                    actions.push(Action::ToggleTerminal);
                }
                if design::tip(design::icon_button(&mut bui, &t, egui_phosphor::regular::FOLDER_OPEN, design::IconBtn::mini()), &t, t!("app.terminal_ir_carpeta")).clicked() {
                    let dir = self.tabs[self.cur].active_col().path.clone();
                    if let Some(term) = self.terminal.as_mut() {
                        term.cd(&dir);
                    }
                    self.term_focus = true;
                }
                let body = egui::Rect::from_min_max(egui::pos2(area.left(), bar.bottom()), area.max);
                let focus = self.term_focus;
                if let Some(term) = self.terminal.as_mut() {
                    let r = term.ui(ui, &t, body, focus);
                    if r.clicked() {
                        self.term_focus = true;
                    }
                }
            }
            let panes = self.panes();
            let (mx, my) = (full.center().x, full.center().y);
            let none = egui::Rect::NOTHING;
            let rects = match panes {
                1 => [full, none, none, none],
                2 => [egui::Rect::from_min_max(full.min, egui::pos2(mx - 0.5, full.max.y)), egui::Rect::from_min_max(egui::pos2(mx + 0.5, full.min.y), full.max), none, none],
                // 2 × 2: arriba 0 y 1, abajo 2 y 3.
                _ => [
                    egui::Rect::from_min_max(full.min, egui::pos2(mx - 0.5, my - 0.5)),
                    egui::Rect::from_min_max(egui::pos2(mx + 0.5, full.min.y), egui::pos2(full.max.x, my - 0.5)),
                    egui::Rect::from_min_max(egui::pos2(full.min.x, my + 0.5), egui::pos2(mx - 0.5, full.max.y)),
                    egui::Rect::from_min_max(egui::pos2(mx + 0.5, my + 0.5), full.max),
                ],
            };
            self.pane_rects = rects;
            // Arrastrando una pestaña: qué tira tiene el hueco (la franja de arriba de cada panel).
            let strips: Vec<egui::Rect> = rects[..panes].iter().map(|r| egui::Rect::from_min_size(r.min, vec2(r.width(), chrome::TITLE_H))).collect();
            chrome::tab_drag_host(&ctx, &strips);
            for p in 0..panes {
                let mut pui = ui.new_child(egui::UiBuilder::new().max_rect(rects[p]).layout(egui::Layout::top_down(egui::Align::Min)));
                pui.set_clip_rect(rects[p]);
                self.render_pane(&mut pui, p, now, &mut actions);
            }
            if panes > 1 {
                ui.painter().line_segment([egui::pos2(mx, full.top()), egui::pos2(mx, full.bottom())], egui::Stroke::new(stroke::HAIR, t.border));
            }
            if panes == 4 {
                ui.painter().line_segment([egui::pos2(full.left(), my), egui::pos2(full.right(), my)], egui::Stroke::new(stroke::HAIR, t.border));
            }
        });

        // ---- arrastrar archivos: etiqueta junto al cursor
        if let Some(drag) = egui::DragAndDrop::payload::<views::DragFiles>(&ctx) {
            if let Some(pos) = ctx.pointer_hover_pos() {
                let n = drag.0.len();
                let label = if n == 1 { fsx::file_name(&drag.0[0]) } else { tf!("comun.elementos", n = n) };
                let (shift, ctrl) = ctx.input(|i| (i.modifiers.shift, i.modifiers.ctrl));
                let mode = if ctrl { t!("app.modo_copiar") } else if shift { t!("app.modo_mover") } else { "" };
                egui::Area::new(Id::new("drag-label")).order(egui::Order::Tooltip).fixed_pos(pos + vec2(sp::L, sp::M)).interactable(false).show(&ctx, |ui| {
                    design::tooltip_frame(&t).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = sp::S;
                            ui.label(egui::RichText::new(egui_phosphor::regular::FILES).font(design::icon_font(icon::M)).color(t.dim));
                            ui.label(egui::RichText::new(label).font(text::small()).color(t.text));
                            if !mode.is_empty() {
                                design::chip(ui, &t, design::Chip::new(mode, design::Tone::Neutral));
                            }
                        });
                    });
                });
            }
        }

        // ---- cola de copias: conflictos y lista de transferencias
        let jobs = self.xfer.snapshot();
        if !self.awaiting.is_empty() {
            let finished: Vec<(u64, bool)> = self.awaiting.iter().copied().filter(|(id, _)| jobs.iter().find(|j| j.id == *id).is_none_or(|j| j.finished())).collect();
            for (id, mv) in finished {
                self.awaiting.retain(|a| a.0 != id);
                let Some(j) = jobs.iter().find(|j| j.id == id) else { continue };
                if j.created.is_empty() {
                    continue;
                }
                self.push_undo(if mv { Undo::Moved(j.created.clone()) } else { Undo::Copied(j.created.iter().map(|c| c.1.clone()).collect()) });
            }
        }
        // Copias que terminaron con "acceso denegado": ofrecer repetirlas como administrador.
        if !self.admin_watch.is_empty() {
            let done: Vec<usize> = (0..self.admin_watch.len()).filter(|&k| jobs.iter().find(|j| j.id == self.admin_watch[k].0).is_none_or(|j| j.finished())).collect();
            for k in done.into_iter().rev() {
                let (id, paths, dest, mv) = self.admin_watch.remove(k);
                let denied = jobs.iter().find(|j| j.id == id).is_some_and(|j| j.errors.iter().any(|e| crate::admin::is_access_denied(e)));
                if denied && self.admin.is_none() {
                    let op = if mv { crate::admin::AdminOp::Move { paths, dest } } else { crate::admin::AdminOp::Copy { paths, dest } };
                    self.admin = Some((t!("app.windows_pide_permiso_administrador_algun").into(), op));
                }
            }
        }
        if let Some(j) = jobs.iter().find(|j| j.state == transfer::State::Conflict) {
            chrome::conflict_dialog(&ctx, &t, j, &mut actions);
        }
        if self.show_transfers {
            if !chrome::transfers_popup(&ctx, &t, &jobs, &mut actions) {
                self.show_transfers = false;
            }
        }
        if jobs.iter().any(|j| !j.finished()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }

        // ---- paleta de comandos y renombrado en lote
        // `target` mira el disco (¿es carpeta?): solo con la paleta abierta.
        if self.palette.open {
            let target = self.target();
            let c = &self.cfg;
            let data = super::commands::PaletteData { workspaces: &c.workspaces, recent: &c.recent_dirs, aliases: &c.aliases, shortcuts: &c.shortcuts };
            self.palette.ui(&ctx, &t, &target, &data, &mut actions);
        }
        self.track_recent();
        theme::load_cjk_if_needed(&ctx);
        {
            let tab = &self.tabs[self.cur];
            if tab.tool.is_none() && !tab.search.active() {
                let dir = tab.active_col().path.clone();
                if fsx::archive::split(&dir).is_none() {
                    crate::quickswitch::set_target(&dir);
                }
            }
        }
        let outcome = self.batch.as_mut().map(|b| (b.ui(&ctx, &t), b.dir.clone()));
        match outcome {
            None | Some((super::tools::Outcome::Open, _)) => {}
            Some((super::tools::Outcome::Cancel, _)) => self.batch = None,
            Some((super::tools::Outcome::Applied(done, errors), dir)) => {
                self.batch = None;
                if !done.is_empty() {
                    self.push_undo(Undo::Batch { dir: dir.clone(), pairs: done });
                }
                self.dirs.reload(&dir);
                if let Some(c) = self.tab().cols.iter_mut().find(|c| c.path == dir) {
                    c.multi.clear();
                    c.cursor = None;
                }
                match errors.len() {
                    0 => self.toast_ok(&ctx, t!("app.renombrado_listo")),
                    n => self.toast_err(&ctx, tf!("app.no_pudieron_renombrar", n = n, error = errors[0])),
                }
            }
        }

        // ---- Vista rápida: su ventana sigue a la selección (o al archivo que se recorre de una
        // selección múltiple); sin nada enfocado muestra «Sin selección», no se cierra.
        // Rayo minimizado: se cierra.
        if self.ql.open && ctx.input(|i| i.viewport().minimized == Some(true)) {
            self.ql.close();
        }
        {
            let (group, from_search) = if self.ql.open { self.ql_group() } else { (Vec::new(), false) };
            let focused = item.as_ref().map(|i| i.path.clone());
            let other = self.ql.pick(focused.as_deref(), &group).filter(|p| Some(p) != focused.as_ref());
            let other_item = other.and_then(|p| self.item_at(&p));
            let ql_item = if other_item.is_some() { other_item.as_ref() } else { item.as_ref() };
            let ql_text = if self.ql.open { self.ql_text_for(&ctx, ql_item) } else { None };
            let env = super::ql::Env { t: &t, tex: &mut self.tex, host: self.prevhost.as_ref(), player: self.player.as_ref(), cfg: &mut self.cfg.quicklook, main: self.hwnd };
            let model = super::ql::Model { item: ql_item, text: ql_text.as_deref(), group: &group, from_search };
            let ql_path = ql_item.map(|i| i.source().to_string());
            let events = self.ql.show(&ctx, env, model);
            self.warm_photos(&ctx, item.as_ref().map(|i| i.source().to_string()), ql_path);
            for e in events {
                match e {
                    super::ql::Event::Close => self.ql.close(),
                    super::ql::Event::Open { path, is_dir } => actions.push(Action::Open { path, is_dir }),
                    super::ql::Event::OpenWith(p) => {
                        self.ql.close();
                        actions.push(Action::OpenWith(p));
                    }
                    super::ql::Event::Reveal(p) => actions.push(Action::Reveal(p)),
                    super::ql::Event::Unblock(p) => actions.push(Action::Unblock(vec![p])),
                    super::ql::Event::SaveCfg => self.save_cfg(),
                }
            }
        }

        // ---- seleccionar por patrón y hash
        if self.pattern.is_some() {
            self.pattern_dialog(&ctx, &mut actions);
        }
        if let Some(h) = &mut self.hash {
            if !h.ui(&ctx, &t) {
                self.hash = None;
            }
        }
        self.track_search_history(&ctx);
        // Lo que pasó al elegir una opción de Windows en el menú de clic derecho.
        match self.shell_menus.as_ref().and_then(|s| s.take_outcome()) {
            Some(fsx::ctxmenu::Outcome::Rename(p)) => {
                if let Some(dir) = fsx::parent_of(&p) {
                    actions.push(Action::StartRename(dir, fsx::file_name(&p)));
                }
            }
            Some(fsx::ctxmenu::Outcome::Invoked(paths)) => {
                for p in &paths {
                    self.dirs.reload(p);
                    if let Some(d) = fsx::parent_of(p) {
                        self.dirs.reload(&d);
                    }
                }
            }
            None => {}
        }
        if !self.follow_moves.is_empty() {
            let now = ctx.input(|i| i.time);
            let moves = std::mem::take(&mut self.follow_moves);
            for (from, to, until) in moves {
                if !fsx::exists_like(&from) && fsx::exists_like(&to) {
                    // Toda la cadena de columnas cambia (la carpeta de arriba ya es otra).
                    let fl = from.to_lowercase();
                    for tab in &mut self.tabs {
                        let p = tab.path().to_string();
                        let pl = p.to_lowercase();
                        if pl == fl || pl.starts_with(&format!("{fl}\\")) {
                            let np = format!("{to}{}", &p[from.len()..]);
                            tab.navigate(&np, false);
                        }
                    }
                    self.dirs.reload(&to);
                } else if now < until {
                    self.follow_moves.push((from, to, until));
                }
            }
            if !self.follow_moves.is_empty() {
                ctx.request_repaint_after(std::time::Duration::from_millis(250));
            }
        }
        if let Some((paths, forever)) = self.lock_report.lock().take() {
            let retry = (if forever { t!("app.volver_intentar_borrar") } else { t!("app.volver_intentar_papelera") }.to_string(), Action::Delete(paths.clone(), forever));
            self.locks = Some(super::tools::LocksDialog::new(paths, Some(t!("app.no_pudo_borrar").into()), Some(retry), &ctx));
        }
        if self.default_dlg.is_some() {
            self.default_dialog(&ctx);
        }
        if let Some(d) = &mut self.lang_dlg {
            match d.ui(&ctx, &t, self.cfg.lang.as_deref()) {
                super::language::LangOut::Open => {}
                super::language::LangOut::Close => self.lang_dlg = None,
                super::language::LangOut::Pick(code) => self.set_language(code),
                super::language::LangOut::ShowFolder(dir) => {
                    self.lang_dlg = None;
                    actions.push(Action::Navigate(dir));
                }
            }
        }
        if let Some(op) = self.admin_report.lock().take() {
            if self.admin.is_none() {
                self.admin = Some((t!("app.windows_no_dejo_hacerlo_tus").into(), op));
            }
        }
        if self.admin.is_some() {
            self.admin_dialog(&ctx);
        }
        if self.confirm_delete.is_some() {
            self.confirm_delete_dialog(&ctx);
        }
        if self.toolbar_dlg {
            self.toolbar_dialog(&ctx);
        }
        if self.conn_form.is_some() {
            self.connection_dialog(&ctx);
        }
        self.poll_connect(&ctx, &mut actions);
        self.check_deletes();
        self.prefetch_menu(&ctx);
        if self.first_run {
            self.first_run_dialog(&ctx);
        }
        if let Some(l) = &mut self.locks {
            if !l.ui(&ctx, &t, &mut actions) {
                self.locks = None;
            } else if std::mem::take(&mut l.release_self) {
                if let Some(h) = &self.prevhost {
                    h.unload();
                }
            }
        }

        // ---- visor de Windows: se coloca donde se pidió; se oculta si algo queda encima
        // (mientras está en la ventana de la Vista rápida, es de ella)
        if let Some(host) = self.prevhost.as_ref().filter(|_| !self.ql.holds_host()) {
            let covered = egui::Popup::is_any_open(&ctx)
                || self.palette.open
                || self.batch.is_some()
                || self.pattern.is_some()
                || self.hash.is_some()
                || self.locks.is_some()
                || self.default_dlg.is_some()
                || self.lang_dlg.is_some()
                || self.admin.is_some()
                || self.first_run
                || chrome::overlay_open(&ctx)
                || self.show_transfers
                || jobs.iter().any(|j| j.state == transfer::State::Conflict)
                || egui::DragAndDrop::has_any_payload(&ctx);
            match want_handler {
                Some(_) if covered => host.hide(),
                Some((path, r)) => {
                    let ppp = ctx.pixels_per_point();
                    let px = [(r.left() * ppp).round() as i32, (r.top() * ppp).round() as i32, (r.width() * ppp).round() as i32, (r.height() * ppp).round() as i32];
                    host.show(&path, px);
                    if host.status_of(&path) == Some(super::prevhost::Status::Loading) {
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                }
                None => host.unload(),
            }
        }

        // ---- aviso flotante
        // Al abrirse un diálogo modal, el aviso pendiente se descarta (quedaría encima del velo).
        let modal = ctx.memory(|m| m.top_modal_layer()).is_some();
        if modal && !self.modal_seen {
            self.toast = None;
        }
        self.modal_seen = modal;
        // Abajo al centro, 16 sobre la barra de estado. Entra con opacidad y 8 px hacia arriba;
        // sale con opacidad. Ambos en BASE.
        if let Some(m) = &self.toast {
            let (at, life) = (m.at, m.life());
            let el = ctx.input(|i| i.time) - at;
            if el > life + dur::BASE as f64 {
                self.toast = None;
            } else {
                let enter = super::motion::since(&ctx, at, dur::BASE);
                let alpha = if el > life {
                    1.0 - super::motion::since(&ctx, at + life, dur::BASE)
                } else {
                    // Despertar justo cuando tiene que empezar a irse.
                    ctx.request_repaint_after(std::time::Duration::from_secs_f64(life - el));
                    enter
                };
                let y = -(h::HEAD + sp::L) + sp::S * (1.0 - enter);
                let spec = design::Toast { text: &m.text, tone: m.tone, keys: m.keys, action: m.action.as_ref().map_or("", |a| a.0.as_str()) };
                let hit = egui::Area::new(Id::new("toast"))
                    .order(egui::Order::Tooltip)
                    .fade_in(false)
                    .anchor(egui::Align2::CENTER_BOTTOM, vec2(0.0, y))
                    .show(&ctx, |ui| {
                        ui.multiply_opacity(alpha);
                        design::toast(ui, &t, spec)
                    })
                    .inner;
                if hit {
                    if let Some((_, a)) = self.toast.take().and_then(|m| m.action) {
                        actions.push(a);
                    }
                }
            }
        }

        // Arrastrar archivos fuera de la ventana: pasa a ser un arrastre de Windows hacia otras apps.
        if let Some(drag) = egui::DragAndDrop::payload::<views::DragFiles>(&ctx) {
            let outside = ctx.input(|i| i.pointer.primary_down() && i.pointer.latest_pos().is_some_and(|p| !i.content_rect().contains(p)));
            if outside {
                self.drag_out = Some(drag.0.clone());
                egui::DragAndDrop::clear_payload(&ctx);
            }
        }
        // Lo soltado desde otra app que nadie recibió (p. ej. sobre la barra lateral) se descarta.
        if !ext_hovering {
            ctx.data_mut(|d| d.remove::<views::ExternalDrag>(views::external_id()));
        }

        // El menú de clic derecho, en sus propias ventanas.
        self.show_menu(&ctx, &mut actions);
        // Lo que cambian las acciones se ve en el cuadro siguiente: pedirlo, aunque no haya
        // entrada (p. ej. el renombrado con clic lento lo dispara un temporizador).
        if !actions.is_empty() {
            ctx.request_repaint();
        }
        for a in actions {
            self.apply(&ctx, a);
        }
        self.resolve_views();
        // Botones de la ventana (arriba a la derecha) y qué partes de la fila de arriba
        // son barra de título, para que Windows sepa dónde se arrastra la ventana.
        let max_button = chrome::window_buttons(&ctx, &t);
        super::win::set_caption(&self.caption, max_button, ctx.pixels_per_point());
        self.perf_overlay(&ctx, frame);
        self.run_drag_out(&ctx);
        if self.dirs.frame <= 3 {
            crate::index::mem_log(&format!("ui: fin del cuadro {}", self.dirs.frame));
        }
        if self.dirs.frame == 2 {
            crate::index::mem_log(&format!("cpu del primer cuadro {:.1} ms", frame.info().cpu_usage.unwrap_or(0.0) * 1000.0));
        }
        self.run_native_menu(&ctx);
        self.update_watched();
        self.dirs.evict();
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        crate::instance::shutdown();
        self.save_cfg();
        // Guardar el índice con su posición en el journal: al abrir solo se leen los cambios.
        self.mgr.save_all();
        self.mgr.shutdown.store(true, Ordering::Relaxed);
    }
}

/// El menú de clic derecho abierto.
struct MenuWin {
    req: super::ctxmenu::MenuReq,
    /// Dónde se hizo clic (píxeles de la pantalla).
    anchor: (i32, i32),
    opened: f64,
    query: String,
    show_hidden: bool,
    /// Submenús abiertos: (fila en el nivel de arriba, altura de esa fila en su ventana).
    subs: Vec<(usize, f32)>,
    /// Qué ventanas ya tienen el aspecto de menú de Windows (un bit por nivel).
    styled: u32,
}

/// Desplazamiento animado de la vista de columnas (cuántas había, dónde estaba y hacia dónde va).
#[derive(Clone, Copy)]
struct HScroll {
    n: usize,
    offset: f32,
    from: f32,
    to: f32,
    start: f64,
}

/// Una fila de «Personalizar barra» (alto `h::ROW`): casilla en la columna del ícono, ícono del
/// comando en `dim`, nombre y atajo en mono. En las elegidas, con el puntero encima, flechas mini
/// en lugar del atajo. Devuelve (tocar la casilla, subir, bajar).
#[allow(clippy::too_many_arguments)]
fn toolbar_row(ui: &mut Ui, t: &Theme, id: Id, on: bool, glyph: &str, label: &str, keys: &str, arrows: Option<(bool, bool)>) -> (bool, bool, bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h::ROW), Sense::hover());
    let r = ui.interact(rect, id, Sense::click());
    let pill = rect.shrink2(vec2(0.0, 1.0));
    let hovered = ui.rect_contains_pointer(pill);
    let p = ui.painter().clone();
    let hov = design::hover_amount(ui.ctx(), id, hovered);
    design::state_fill(&p, t, pill, design::radius::M, hov, r.is_pointer_button_down_on(), design::Sel::None);
    let cy = pill.center().y;
    let mut x = pill.left() + sp::S;
    design::check_icon(&p, t, egui::Rect::from_center_size(egui::pos2(x + icon::M / 2.0, cy), vec2(icon::M, icon::M)), on);
    x += icon::M + sp::S;
    p.text(egui::pos2(x + icon::M / 2.0, cy), egui::Align2::CENTER_CENTER, glyph, design::icon_font(icon::M), t.dim);
    x += icon::M + sp::S;
    let mut right = pill.right() - sp::S;
    let (mut up, mut down) = (false, false);
    match arrows {
        Some((can_up, can_down)) if hovered => {
            // De derecha a izquierda: bajar, subir.
            let at = |k: f32| egui::Rect::from_center_size(egui::pos2(pill.right() - sp::XS - h::CHIP / 2.0 - k * (h::CHIP + sp::XS), cy), vec2(h::CHIP, h::CHIP));
            let o = |enabled| design::IconBtn { enabled, ..design::IconBtn::mini() };
            down = design::icon_button_at(ui, t, at(0.0), id.with("down"), egui_phosphor::regular::ARROW_DOWN, o(can_down)).clicked();
            up = design::icon_button_at(ui, t, at(1.0), id.with("up"), egui_phosphor::regular::ARROW_UP, o(can_up)).clicked();
            right = at(1.0).left() - sp::S;
        }
        _ if !keys.is_empty() => right = design::keys_text(&p, t, egui::pos2(right, cy), keys).left() - sp::S,
        _ => {}
    }
    let mut job = egui::text::LayoutJob::single_section(label.to_string(), egui::TextFormat::simple(text::body(), t.text));
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - x).max(0.0));
    let g = p.layout_job(job);
    p.galley(egui::pos2(x, cy - g.size().y / 2.0), g, t.text);
    (r.clicked(), up, down)
}

/// La rama de git en la barra de estado, después del texto de la izquierda: `· [ícono] main · 3 cambios`.
/// El glifo va con la fuente de íconos (la mono no lo tiene) y el texto en mono chica, `dim`.
fn git_status(ui: &mut Ui, t: &Theme, left: &str, branch: &str, changes: usize) {
    let r = ui.max_rect();
    let p = ui.painter();
    let cy = r.center().y;
    let sep = "  ·  ";
    let mut x = r.left() + sp::M;
    if !left.is_empty() {
        x += design::text_width(p, left, text::mono_s());
        x = design::mono_label(p, egui::pos2(x, cy), egui::Align2::LEFT_CENTER, sep, t.dim).right();
    }
    p.text(egui::pos2(x + icon::S / 2.0, cy), egui::Align2::CENTER_CENTER, egui_phosphor::regular::GIT_BRANCH, design::icon_font(icon::S), t.dim);
    x += icon::S + sp::XS;
    let mut s = branch.to_string();
    if changes > 0 {
        s.push_str(sep);
        s.push_str(&tp!(changes, "app.cambios_git"));
    }
    design::mono_label(p, egui::pos2(x, cy), egui::Align2::LEFT_CENTER, &s, t.dim);
}

type LockReport = Arc<Mutex<Option<(Vec<String>, bool)>>>;

/// Lo que sigue ahí después de borrar: ¿quién lo tiene abierto? Si nadie, lo más probable es
/// que falte permiso (se ofrece repetirlo como administrador).
fn report_leftovers(list: Vec<String>, forever: bool, report: &LockReport, admin_report: &Arc<Mutex<Option<crate::admin::AdminOp>>>) {
    let left: Vec<String> = list.into_iter().filter(|p| std::fs::symlink_metadata(fsx::long_path(p)).is_ok()).collect();
    if left.is_empty() {
        return;
    }
    if fsx::locks::who_uses(&left).is_ok_and(|l| !l.is_empty()) {
        *report.lock() = Some((left, forever));
    } else {
        *admin_report.lock() = Some(crate::admin::AdminOp::Delete { paths: left, forever });
    }
}
