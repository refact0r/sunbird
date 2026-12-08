//! Element rules ([`phoenix_themes::elements`]) applied to Discord's elements
//! as each is laid out or painted.
//!
//! Every function the rules need is hooked in `install`, before Discord's own
//! code runs, and stays hooked. A hook with no rule of its kind in effect
//! passes its call straight on.
//!
//! `mana_theme` publishes the active theme's rules here with its tokens, from
//! whatever thread applied the theme, with the font files they bring
//! registered. The UI thread's theme flush puts the newest in effect for
//! Discord's mode. Layout and painting run on that thread too, so the hooks
//! read the rules in effect without a lock.
//!
//! If anything of element rules fails, a locator, a hook or a panic inside
//! one, they are off for the rest of the run: every hook passes its calls on,
//! and the theme's tokens and the rest of Sunbird carry on.

/// A [`Hook`] whose detour hands its [`Call`] to `$run`.
macro_rules! hook {
   ($what:literal, $run:expr) => {{
      unsafe extern "C-unwind" fn detour(
         x0: usize,
         x1: usize,
         x2: usize,
         x3: usize,
         x4: usize,
         x5: usize,
         x6: usize,
         x7: usize,
         d0: f64,
         d1: f64,
         d2: f64,
         d3: f64,
         d4: f64,
         d5: f64,
         d6: f64,
         d7: f64,
      ) -> usize {
         let call = $crate::elements::Call {
            x: [x0, x1, x2, x3, x4, x5, x6, x7],
            d: [d0, d1, d2, d3, d4, d5, d6, d7],
         };
         // SAFETY: Discord's own call of the hooked function.
         unsafe { $run(call) }
      }
      $crate::elements::Hook {
         what: $what,
         detour,
         original: std::sync::OnceLock::new(),
      }
   }};
}

mod label;
mod layout;
mod paint;
mod path;

use std::{
   cell::RefCell,
   fs,
   ops::Deref,
   panic::{
      self,
      AssertUnwindSafe,
   },
   path::{
      Path,
      PathBuf,
   },
   rc::Rc,
   sync::{
      Arc,
      Mutex,
      Once,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU32,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_hook::image::Image;
use phoenix_sigs::{
   index::Isa,
   locate::{
      elements::{
         ElementLayout,
         ElementStyles,
         NodeLayout,
      },
      elements_target,
      gpui_layout::GpuiLayout,
      paint::{
         Paints,
         TextLayout,
      },
      svg::SvgLayout,
   },
};
use phoenix_themes::{
   Color,
   ThemeMode,
   elements::{
      Elements,
      Face,
      Sheet,
      Src,
      props::Measures,
      selector::Target,
   },
};

use crate::{
   mana_theme::color_to_hsla,
   notices,
};

/// What the hooks need from the binary, found in `install`.
struct Found {
   layout: ElementLayout,
   styles: ElementStyles,
   gpui:   &'static GpuiLayout,
   paints: Paints,
   /// `None` where labels are off.
   text:   Option<TextLayout>,
   nodes:  NodeLayout,
   svg:    SvgLayout,
   names:  path::Names,
}

impl Found {
   /// The ID stack of `window`, unless it is null.
   ///
   /// # Safety
   /// `window` is null or the live `Window` Discord is laying out or painting
   /// in.
   unsafe fn stack(&self, window: usize) -> Option<path::Stack<'_>> {
      // SAFETY: forwarded from the caller.
      (window != 0).then(|| unsafe {
         path::Stack::of(window as *const u8, &self.layout.id_stack, &self.names)
      })?
   }
}

static FOUND: OnceLock<Found> = OnceLock::new();
/// Why element rules are off for this run.
static OFF: Mutex<Option<String>> = Mutex::new(None);
static PUBLISHED: Mutex<Published> = Mutex::new(Published {
   read:       None,
   elements:   None,
   fonts:      Vec::new(),
   registered: Vec::new(),
   new:        false,
});
/// Discord's zoom, as `f32` bits.
static ZOOM: AtomicU32 = AtomicU32::new(0x3F80_0000);
/// A zoom Discord has not drawn yet.
static ZOOMED: AtomicBool = AtomicBool::new(false);
/// The widths `measure-width` read, as `f32` bits at 100%, NaN until read.
static MEASURED: [AtomicU32; Measures::MOST] =
   [const { AtomicU32::new(0x7FC0_0000) }; Measures::MOST];

/// The newest rules `apply` was given, and the font files they bring.
struct Published {
   /// As read, problems and all, though it holds no rule.
   read:       Option<Arc<Elements>>,
   elements:   Option<Arc<Elements>>,
   fonts:      Fonts,
   /// Each font file registered this run, with the families in it.
   registered: Vec<(PathBuf, Vec<String>)>,
   /// Not yet taken by a flush.
   new:        bool,
}

/// Each `url()` of the faces whose file registered, with the families in it.
type Fonts = Vec<(String, Vec<String>)>;

thread_local! {
   /// The rules in effect, on the UI thread.
   static IN_EFFECT: RefCell<Option<Rc<InEffect>>> = const { RefCell::new(None) };
   static FLUSHED: RefCell<Flushed> = RefCell::default();
}

/// Locates and hooks what element rules need where they run, and says nothing
/// elsewhere until a theme brings them.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !elements_target(Isa::HOST, image.format) {
      *OFF.lock().unwrap_or_else(PoisonError::into_inner) =
         Some("element rules need macOS on Apple silicon".to_owned());
      return;
   }
   let found = (|| {
      let fade = crate::located::SCALE_FADE.get(ix)?.layout;
      Ok::<_, String>(Found {
         layout: crate::located::ELEMENT_LAYOUT.get(ix)?,
         styles: crate::located::ELEMENT_STYLES.get(ix)?,
         gpui:   crate::gpui::layout().ok_or("GPUI layouts did not decode")?,
         paints: crate::located::ELEMENT_PAINTS.get(ix)?,
         text:   crate::located::ELEMENT_LABELS.get(ix).map_err(|why| label::stop(&why)).ok(),
         nodes:  crate::located::ELEMENT_NODES.get(ix)?,
         svg:    crate::located::ELEMENT_SVG.get(ix)?,
         names:  path::Names::new((fade.element_id_tag, fade.element_id_str), image),
      })
   })();
   if let Err(err) = found.and_then(|found| attach(image, FOUND.get_or_init(|| found))) {
      off(err);
   }
}

/// Hooks every function, up to the first that does not go in.
fn attach(image: &Image<'static>, found: &Found) -> Result<(), String> {
   let [glyph, picture, svg, quad] = &paint::HOOKS;
   let hooks = [
      (&layout::DIV, found.layout.div_layout),
      (&layout::CHILDREN, found.layout.children_layout),
      (&layout::NODE, found.nodes.request),
      (&layout::SVG, found.svg.layout),
      (glyph, found.paints.glyph),
      (picture, found.paints.image),
      (svg, found.paints.svg),
      (quad, found.paints.quad),
   ];
   for (hook, target) in hooks {
      let detour = hook.detour as *const () as usize;
      // SAFETY: `prepare` runs before Discord's threads reach `target`, and
      // the detour passes on every register an argument of it can be in.
      let original = unsafe { crate::hook::<PassFn>(image, target, detour, hook.what) }
         .ok_or_else(|| format!("{} did not hook", hook.what))?;
      let _ = hook.original.set(original);
   }
   let hooked = hooks.map(|(hook, target)| format!("{} {target:#x}", hook.what));
   log::info!("element rules: hooked {}", hooked.join(", "));
   Ok(())
}

/// Switches element rules off for the rest of the run, at once on the UI
/// thread and everywhere at the next flush.
fn off(why: String) {
   let mut off = OFF.lock().unwrap_or_else(PoisonError::into_inner);
   if off.is_some() {
      return;
   }
   log::warn!("element rules: off for this run: {why}");
   *off = Some(why);
   drop(off);
   let _ = IN_EFFECT.try_with(RefCell::take);
   crate::mana_theme::request_apply();
}

/// Tells the user once that the theme's element rules are not applied.
fn tell(why: &str) {
   static TOLD: Once = Once::new();
   TOLD.call_once(|| {
      let body = format!("{why}. The theme's colors still apply.");
      let _ = std::thread::Builder::new().spawn(move || {
         let notice = notices::Notice::plain("Sunbird", "Element rules are off", Some(&body));
         notices::show_when_ready(notice, Duration::from_secs(30));
      });
   });
}

/// Runs a hook's own work, and switches element rules off if it panics.
fn guard(what: &str, work: impl FnOnce()) {
   if panic::catch_unwind(AssertUnwindSafe(work)).is_err() {
      off(format!("a panic while {what}"));
   }
}

/// Publishes `elements`, the rules of the active theme `file`, for the next
/// flush, and reports what reading them left out, rules or none.
pub fn apply(elements: Option<&Arc<Elements>>, file: &str, home: Option<&Path>) {
   let published = &mut *PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner);
   if published.read.as_ref() == elements {
      return;
   }
   published.read = elements.cloned();
   for problem in elements.iter().flat_map(|elements| &elements.problems) {
      log::warn!("element rules: {file}: {problem}");
   }
   let elements = elements.filter(|elements| !elements.is_empty());
   if published.elements.as_ref() == elements {
      return;
   }
   if let Some(zoom) = home.and_then(read_zoom) {
      ZOOM.store(zoom.to_bits(), Ordering::Relaxed);
   }
   published.elements = elements.cloned();
   published.fonts = elements
      .map_or_default(|elements| fonts(&elements.faces, file, home, &mut published.registered));
   published.new = true;
}

/// Registers the font files of `faces`, those inside the themes folder, that
/// are not in `registered` yet. None is unregistered: Discord keeps the fonts
/// it looked up, and may look for their family again.
fn fonts(
   faces: &[Face],
   file: &str,
   home: Option<&Path>,
   registered: &mut Vec<(PathBuf, Vec<String>)>,
) -> Fonts {
   let themes = home.map(|home| home.join("themes"));
   let contained = |url: &str| {
      let themes = themes.as_deref()?;
      let path = fs::canonicalize(themes.join(url)).ok()?;
      path.starts_with(fs::canonicalize(themes).ok()?).then_some(path)
   };
   let mut families = |url: &str| {
      let path = contained(url).ok_or_else(|| format!("no font file {url} in the themes folder"))?;
      if let Some((_, families)) = registered.iter().find(|(known, _)| *known == path) {
         return Ok(families.clone());
      }
      let families = crate::gpui_font::register(&path)?;
      registered.push((path, families.clone()));
      Ok::<_, String>(families)
   };
   faces
      .iter()
      .filter_map(|face| {
         let Src::Url(url) = &face.src else {
            return None;
         };
         families(url)
            .inspect_err(|err| log::warn!("element rules: {file}: line {}: {err}", face.line))
            .ok()
            .map(|families| (url.clone(), families))
      })
      .collect()
}

/// Follows Discord's zoom while a theme has element rules: whether it changed.
pub fn follow_zoom(home: &Path) -> bool {
   if PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner).elements.is_none() {
      return false;
   }
   let Some(zoom) = read_zoom(home) else {
      return false;
   };
   let changed = ZOOM.swap(zoom.to_bits(), Ordering::Relaxed) != zoom.to_bits();
   if changed {
      ZOOMED.store(true, Ordering::Release);
   }
   changed
}

/// Puts the newest published rules in effect for Discord's `mode`: whether
/// Discord has to draw everything again. On the UI thread only.
pub fn flush(mode: ThemeMode) -> bool {
   FLUSHED.try_with(|flushed| flushed.borrow_mut().flush(mode)).unwrap_or(false)
}

/// What the flush keeps from one to the next.
#[derive(Default)]
struct Flushed {
   elements:   Option<Arc<Elements>>,
   fonts:      Fonts,
   /// What the last flush put in effect, which `off` may have taken since.
   showing:    Option<(Arc<Elements>, ThemeMode)>,
   generation: u64,
}

impl Flushed {
   fn flush(&mut self, mode: ThemeMode) -> bool {
      let taken = {
         let mut published = PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner);
         std::mem::take(&mut published.new)
            .then(|| (published.elements.clone(), published.fonts.clone()))
      };
      if let Some((elements, fonts)) = taken {
         (self.elements, self.fonts) = (elements, fonts);
      }
      let why = OFF.lock().unwrap_or_else(PoisonError::into_inner).clone();
      if let (Some(why), Some(_)) = (&why, &self.elements) {
         tell(why);
      }
      let showing = self.elements.clone().filter(|_| why.is_none());
      let same = match (&self.showing, &showing) {
         (Some((before, was)), Some(now)) => Arc::ptr_eq(before, now) && *was == mode,
         (None, None) => true,
         _ => false,
      };
      if same && !ZOOMED.swap(false, Ordering::AcqRel) {
         return false;
      }
      self.fonts(showing.as_deref());
      for width in &MEASURED {
         width.store(f32::NAN.to_bits(), Ordering::Relaxed);
      }
      self.generation += 1;
      let generation = self.generation;
      let repaint = self.showing.is_some() || showing.is_some();
      self.showing = showing.clone().map(|elements| (elements, mode));
      let showing = showing.map(|elements| Rc::new(InEffect { elements, mode, generation }));
      let found = FOUND.get().and_then(|found| found.text.as_ref());
      if let (Some(sheet), Some(found)) = (&showing, found) {
         let labels = sheet.rules.iter().map(|rule| label::Label::of(&rule.props));
         let labels = labels.filter(|label| !label.text.is_empty());
         crate::gpui_font::want(found.font, labels.map(|label| (label.family, label.weight)));
      }
      IN_EFFECT.set(showing);
      repaint
   }

   /// Makes Discord's families stand for those the faces of `elements` name: a
   /// `local()` family, or the one family in a `url()`'s file. A `url()` face
   /// named for its file's own family only registers it. A `local()` face
   /// naming a family the theme brings in files, none of which registered, is
   /// left out unless that family is installed, as CSS leaves out a `local()`
   /// font that is not there. Without `elements`, Discord's families are their
   /// own.
   fn fonts(&self, elements: Option<&Elements>) {
      let Some(elements) = elements else {
         crate::gpui_font::set_theme([]);
         return;
      };
      let in_file = |url: &str| {
         self.fonts.iter().find(|(known, _)| known == url).map(|(_, families)| families)
      };
      let installed = std::cell::OnceCell::new();
      let missing = |family: &str| {
         let mut urls = elements
            .faces
            .iter()
            .filter_map(|face| {
               match &face.src {
                  Src::Url(url) if face.family.eq_ignore_ascii_case(family) => Some(url),
                  Src::Url(_) | Src::Local(_) => None,
               }
            })
            .peekable();
         urls.peek().is_some()
            && urls.all(|url| in_file(url).is_none())
            && !installed
               .get_or_init(crate::gpui_font::families)
               .iter()
               .any(|name| name.eq_ignore_ascii_case(family))
      };
      let named = elements.faces.iter().filter_map(|face| {
         let family = match &face.src {
            Src::Local(family) if missing(family) => return None,
            Src::Local(family) => family,
            Src::Url(url) => {
               let families = in_file(url)?;
               if families.contains(&face.family) {
                  return None;
               }
               match families.as_slice() {
                  [only] if crate::gpui_font::is_discords(&face.family) => only,
                  _ => {
                     let holds = families.join(", ");
                     log::warn!("element rules: line {}: {url} holds {holds}, not {}", face.line, face.family);
                     return None;
                  },
               }
            },
         };
         (*family != face.family).then_some((face.family.as_str(), family.as_str()))
      });
      for name in crate::gpui_font::set_theme(named) {
         log::warn!("element rules: @font-face for {name}: only Discord's families take another");
      }
   }
}

/// Every register an argument can be in: the integer ones, then the float
/// ones whole.
type PassFn = unsafe extern "C-unwind" fn(
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
   f64,
   f64,
   f64,
   f64,
   f64,
   f64,
   f64,
   f64,
) -> usize;

/// The registers of one call, so that a hook passes on whatever the function
/// takes, and not only what the hook reads.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Call {
   x: [usize; 8],
   d: [f64; 8],
}

impl Call {
   /// A call of our own, zero in every register not given.
   fn new<const X: usize, const D: usize>(ints: [usize; X], floats: [f32; D]) -> Self {
      let mut call = Self {
         x: [0; 8],
         d: [0.0; 8],
      };
      call.x[..X].copy_from_slice(&ints);
      call.d[..D].copy_from_slice(&floats.map(|float| f64::from_bits(float.to_bits().into())));
      call
   }
}

/// A function element rules run in front of.
struct Hook {
   what:     &'static str,
   detour:   PassFn,
   original: OnceLock<PassFn>,
}

impl Hook {
   /// Runs the original function.
   ///
   /// # Safety
   /// `call` is Discord's own call of it, or has the arguments it takes.
   unsafe fn pass(&self, call: &Call) -> usize {
      let Call {
         x: [x0, x1, x2, x3, x4, x5, x6, x7],
         d: [d0, d1, d2, d3, d4, d5, d6, d7],
      } = *call;
      // SAFETY: forwarded from the caller.
      unsafe {
         self.original.wait()(
            x0, x1, x2, x3, x4, x5, x6, x7, d0, d1, d2, d3, d4, d5, d6, d7,
         )
      }
   }
}

/// The rules of the mode in effect.
struct InEffect {
   elements:   Arc<Elements>,
   mode:       ThemeMode,
   /// Counts what the flush put in effect, for what is kept per sheet.
   generation: u64,
}

impl Deref for InEffect {
   type Target = Sheet;

   fn deref(&self) -> &Sheet {
      self.elements.get(self.mode)
   }
}

/// Whether `sheet` has rules applied as an element is laid out, which the
/// layout hooks need to follow the path.
fn lays_out(sheet: &Sheet) -> bool {
   let ending = |target| sheet.index.any_ending_in(target);
   sheet.index.has_containers() || ending(Target::Node) || ending(Target::Svg)
}

/// What `background-tint: by` makes of Discord's solid color `under`.
fn tint(under: [f32; 4], by: Color) -> [f32; 4] {
   let [hue, saturation, lightness, alpha] = color_to_hsla(by, None);
   [hue, saturation, lightness, under[3] * alpha]
}

/// The rules in effect, if there are any and they are `wanted`. Asked for
/// every glyph painted, so it clones nothing to say no.
fn sheet(wanted: impl FnOnce(&Sheet) -> bool) -> Option<Rc<InEffect>> {
   IN_EFFECT
      .try_with(|now| now.borrow().as_ref().filter(|sheet| wanted(sheet)).cloned())
      .ok()
      .flatten()
}

fn zoom() -> f32 {
   f32::from_bits(ZOOM.load(Ordering::Relaxed))
}

fn measured() -> [f32; Measures::MOST] {
   MEASURED.each_ref().map(|width| f32::from_bits(width.load(Ordering::Relaxed)))
}

/// Discord multiplies each size it writes into a style by its zoom, which it
/// saves as `"desktop.appearance.zoom": "150"` in `device_prefs.json` beside
/// Sunbird's home.
fn read_zoom(home: &Path) -> Option<f32> {
   #[derive(serde::Deserialize)]
   struct Prefs {
      #[serde(rename = "desktop.appearance.zoom")]
      zoom: Percent,
   }
   #[derive(serde::Deserialize)]
   #[serde(untagged)]
   enum Percent {
      Number(f32),
      Text(String),
   }
   let prefs = std::fs::read_to_string(home.parent()?.join("device_prefs.json")).ok()?;
   let percent = match serde_json::from_str::<Prefs>(&prefs).ok()?.zoom {
      Percent::Number(percent) => percent,
      Percent::Text(text) => text.trim().parse().ok()?,
   };
   (25.0..=400.0).contains(&percent).then_some(percent / 100.0)
}

#[cfg(test)]
mod tests {
   use std::sync::{
      Arc,
      PoisonError,
   };

   use phoenix_themes::{
      Color,
      ThemeConfig,
      ThemeMode,
      ThemeSpec,
      save_config,
   };

   use super::{
      OFF,
      PUBLISHED,
      Published,
      apply,
      flush,
      follow_zoom,
      guard,
      off,
      sheet,
      zoom,
   };
   use crate::mana_theme::{
      self,
      tests::{
         TEST_LOCK,
         reset_for_test,
         shown,
      },
   };

   fn reset() {
      *OFF.lock().unwrap_or_else(PoisonError::into_inner) = None;
      *PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner) = Published {
         read:       None,
         elements:   None,
         fonts:      Vec::new(),
         registered: Vec::new(),
         new:        true,
      };
      flush(ThemeMode::Dark);
   }

   /// Rules applied from another thread take effect only when the UI thread
   /// flushes, in Discord's mode; a mode switch redraws only when the theme
   /// has rules.
   #[test]
   fn rules_take_effect_at_the_flush_in_discords_mode() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      reset();
      let css = "#a { gap: 1px; }\n.theme-light { #b { gap: 2px; } }";
      let elements = Arc::new(ThemeSpec::parse_css(css).elements);
      std::thread::scope(|scope| scope.spawn(|| apply(Some(&elements), "t", None)).join())
         .expect("apply");
      assert!(sheet(|_| true).is_none(), "nothing in effect before the flush");
      for (mode, rules) in [(ThemeMode::Dark, 1), (ThemeMode::Light, 2)] {
         assert!(flush(mode), "{mode:?} redraws");
         assert_eq!(sheet(|_| true).map(|sheet| sheet.rules.len()), Some(rules), "{mode:?}");
         assert!(!flush(mode), "{mode:?} again draws nothing");
      }
      apply(None, "t", None);
      assert!(flush(ThemeMode::Light));
      assert!(sheet(|_| true).is_none());
      assert!(!flush(ThemeMode::Dark), "a mode switch without rules draws nothing");
      reset();
   }

   /// However element rules fail, they go off as a whole, stay off when the
   /// theme is applied again, and the theme's tokens show as before.
   #[test]
   fn failing_element_rules_leave_the_tokens_alone() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      let home = std::env::temp_dir().join(format!("sunbird-off-test-{}", std::process::id()));
      std::fs::create_dir_all(home.join("themes")).expect("themes folder");
      std::fs::write(
         home.join("themes/t.theme.css"),
         ":root { --radius-scale: 1.2; --background-base-low: #102030; }\n#nav { gap: 4px; }",
      )
      .expect("theme");
      let config = ThemeConfig {
         active: Some("t.theme.css".to_owned()),
         ..ThemeConfig::default()
      };
      save_config(&home.join("themes.json"), &config).expect("themes.json");
      let causes: [(&str, fn()); 2] = [
         ("a locator misses", || off("element layout: no div layout".to_owned())),
         ("a hook panics", || guard("styling a container", || panic!("in a hook"))),
      ];
      for (cause, fail) in causes {
         reset_for_test();
         reset();
         mana_theme::load_persisted(&home);
         flush(ThemeMode::Dark);
         assert!(sheet(|_| true).is_some_and(|sheet| sheet.rules.len() == 1), "{cause}");
         fail();
         assert!(sheet(|_| true).is_none(), "{cause}: off at once");
         mana_theme::load_persisted(&home);
         flush(ThemeMode::Dark);
         assert!(sheet(|_| true).is_none(), "{cause}: element rules stay off");
         assert_eq!(mana_theme::radius_scale(), Some(1.2), "{cause}");
         assert_eq!(shown("background-base-low"), Some(Color::rgb(0x10, 0x20, 0x30)), "{cause}");
      }
      reset_for_test();
      reset();
      let _ = std::fs::remove_dir_all(&home);
   }

   /// A url face's name stands for the family in its file, so a theme can
   /// make `gg sans` a font it brings.
   #[cfg(target_os = "macos")]
   #[test]
   fn a_url_face_makes_its_name_the_family_in_its_file() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      reset();
      let home = std::env::temp_dir().join(format!("sunbird-font-test-{}", std::process::id()));
      std::fs::create_dir_all(home.join("themes/fonts")).expect("fonts folder");
      std::fs::copy("/System/Library/Fonts/Geneva.ttf", home.join("themes/fonts/g.ttf"))
         .expect("a font file");
      let css = "@font-face { font-family: \"gg sans\"; src: url(\"fonts/g.ttf\"); }";
      let elements = Arc::new(ThemeSpec::parse_css(css).elements);
      apply(Some(&elements), "t", Some(&home));
      flush(ThemeMode::Dark);
      assert_eq!(crate::gpui_font::theme().0, "Geneva");
      reset();
      assert_eq!(crate::gpui_font::theme().0, "");
      let _ = std::fs::remove_dir_all(&home);
   }

   /// A `local()` face naming a family the theme's files were to bring, none
   /// of them there, leaves Discord's family its own.
   #[test]
   fn a_local_face_needs_its_family_there() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      reset();
      let home =
         std::env::temp_dir().join(format!("sunbird-local-face-test-{}", std::process::id()));
      std::fs::create_dir_all(home.join("themes")).expect("themes folder");
      let css = "@font-face { font-family: \"Sunbird Missing\"; src: url(\"fonts/missing.ttf\"); }
                 @font-face { font-family: \"gg sans\"; src: local(\"sunbird missing\"); }
                 @font-face { font-family: \"gg sans mono\"; src: local(\"Menlo\"); }";
      let elements = Arc::new(ThemeSpec::parse_css(css).elements);
      apply(Some(&elements), "t", Some(&home));
      flush(ThemeMode::Dark);
      assert_eq!(crate::gpui_font::theme(), ("", "Menlo"));
      reset();
      let _ = std::fs::remove_dir_all(&home);
   }

   /// Discord's zoom is followed while it runs, not only when a theme loads.
   #[test]
   fn the_zoom_is_followed_after_the_theme_loads() {
      let _guard = TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
      let root = std::env::temp_dir().join(format!("sunbird-zoom-test-{}", std::process::id()));
      let home = root.join("sunbird");
      std::fs::create_dir_all(&home).expect("home");
      let prefs = |percent: &str| {
         std::fs::write(root.join("device_prefs.json"), format!(r#"{{"desktop.appearance.zoom": "{percent}"}}"#))
            .expect("prefs");
      };
      prefs("150");
      let elements = Arc::new(ThemeSpec::parse_css("#a { gap: 1px; }").elements);
      apply(Some(&elements), "t", Some(&home));
      assert!((zoom() - 1.5).abs() < f32::EPSILON);
      prefs("90");
      assert!(follow_zoom(&home));
      assert!((zoom() - 0.9).abs() < f32::EPSILON);
      assert!(!follow_zoom(&home), "unchanged");
      prefs("100");
      follow_zoom(&home);
      reset();
      let _ = std::fs::remove_dir_all(&root);
   }
}
