//! What the hint scripts ask a page, and the reading of their answers: a
//! list of rectangles from a browser that may send anything, kept to a
//! bounded number of rectangles inside the page without building the
//! answer in memory first, and the one rectangle a click looks up.

use serde::de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::value::RawValue;
use view_core::native::browser_view::{HintTarget, PageRect, MAX_HINTS};

use super::parse_str;

/// The script [`hint_targets`] reads the answer of: the bounding rectangle,
/// `[left, top, width, height]` in CSS pixels, of each link, button,
/// field, `summary` and element a role, a click handler or a tab stop
/// marks as one a person can act on, that is inside the viewport, visible,
/// and the thing at the centre of its part inside the viewport, at most
/// [`MAX_HINTS`] of them. The page's own elements come first, then those
/// inside its open shadow roots, eight roots deep at most. Embedded frames
/// are not searched.
///
/// The elements it answered for stay in `viewHints`, a global of the
/// isolated world it runs in, where [`CLICK_SCRIPT`] finds them. It writes
/// nothing to the page, adds no listener and calls no function of the
/// page's own.
pub const HINT_SCRIPT: &str = r#"(() => {
  const selector = 'a[href], button, input:not([type="hidden"]), select, textarea, summary, '
    + '[role="button"], [role="link"], [role="tab"], [role="menuitem"], [role="checkbox"], '
    + '[onclick], [tabindex]:not([tabindex="-1"])';
  const width = innerWidth;
  const height = innerHeight;
  const kept = [];
  const rects = [];
  const look = (root, depth) => {
    for (const element of root.querySelectorAll(selector)) {
      if (rects.length >= 300) {
        return;
      }
      const r = element.getBoundingClientRect();
      const left = Math.max(r.left, 0);
      const top = Math.max(r.top, 0);
      const right = Math.min(r.right, width);
      const bottom = Math.min(r.bottom, height);
      if (!(r.width > 0 && r.height > 0 && right > left && bottom > top)) {
        continue;
      }
      const at = root.elementFromPoint((left + right) / 2, (top + bottom) / 2);
      if (at === null || (at !== element && !element.contains(at))) {
        continue;
      }
      const style = getComputedStyle(element);
      if (style.visibility === 'hidden' || style.display === 'none') {
        continue;
      }
      kept.push(element);
      rects.push([r.left, r.top, r.width, r.height]);
    }
    if (depth >= 8) {
      return;
    }
    for (const host of root.querySelectorAll('*')) {
      if (rects.length >= 300) {
        return;
      }
      if (host.shadowRoot !== null) {
        look(host.shadowRoot, depth + 1);
      }
    }
  };
  look(document, 0);
  globalThis.viewHints = kept;
  return rects;
})()"#;

/// The function [`locate`] calls with an element's place in the answer
/// of [`HINT_SCRIPT`], run in the same isolated world: the element's
/// rectangle now, `[left, top, width, height]` in CSS pixels clipped to the
/// viewport, when it is still in the document, still inside the viewport
/// and still the thing at the centre of that rectangle, and `null`
/// otherwise. It only reads.
pub const CLICK_SCRIPT: &str = r#"((index) => {
  const element = (globalThis.viewHints || [])[index];
  if (element === undefined || !element.isConnected) {
    return null;
  }
  const r = element.getBoundingClientRect();
  const left = Math.max(r.left, 0);
  const top = Math.max(r.top, 0);
  const right = Math.min(r.right, innerWidth);
  const bottom = Math.min(r.bottom, innerHeight);
  if (!(right > left && bottom > top)) {
    return null;
  }
  const at = element.getRootNode().elementFromPoint((left + right) / 2, (top + bottom) / 2);
  if (at === null || (at !== element && !element.contains(at))) {
    return null;
  }
  return [left, top, right - left, bottom - top];
})"#;

/// The expression that runs [`CLICK_SCRIPT`] for the element at place
/// `element` of the hint script's answer.
#[must_use]
pub fn locate(element: usize) -> String {
    format!("{CLICK_SCRIPT}({element})")
}

/// The value a `Runtime.evaluate` reply returned, or `None` for a reply
/// carrying an exception or no value.
fn returned(result: &RawValue) -> Option<&RawValue> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire<'a> {
        #[serde(borrow)]
        result: Option<&'a RawValue>,
        exception_details: Option<IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct RemoteObject<'a> {
        #[serde(borrow)]
        value: Option<&'a RawValue>,
    }
    parse_str::<Wire<'_>>(result)
        .ok()
        .filter(|wire| wire.exception_details.is_none())
        .and_then(|wire| wire.result)
        .and_then(|object| parse_str::<RemoteObject<'_>>(object).ok())
        .and_then(|object| object.value)
}

/// The elements in the reply to [`super::evaluate_in`] of [`HINT_SCRIPT`],
/// each named by its place in the answer and its rectangle held to a page
/// `page` pixels wide and high, at most [`MAX_HINTS`]. Anything that is
/// not a list of four numbers is dropped, and so is a rectangle with a side
/// that is not a positive finite number or with nothing inside the page.
/// `None` when the page could not be looked at: a reply that carries an
/// exception or whose value is no list.
#[must_use]
pub fn hint_targets(result: &RawValue, page: (u32, u32)) -> Option<Vec<HintTarget>> {
    let value = returned(result)?;
    let page = (f64::from(page.0), f64::from(page.1));
    let mut de = serde_json::Deserializer::from_str(value.get());
    OnPage(page)
        .deserialize(&mut de)
        .ok()
        .filter(|_| de.end().is_ok())
}

/// The rectangle in the reply to [`super::evaluate_in`] of [`locate`],
/// held to a page `page` pixels wide and high, or `None` when the element
/// is gone, the reply carries an exception or anything else.
#[must_use]
pub fn located_rect(result: &RawValue, page: (u32, u32)) -> Option<PageRect> {
    let value = returned(result)?;
    let Quad(quad) = parse_str::<Quad>(value).ok()?;
    on_page(quad?, (f64::from(page.0), f64::from(page.1)))
}

/// `[left, top, width, height]` held to a page `page` pixels wide and high,
/// or `None` when nothing of it is on the page.
fn on_page(quad: [f64; 4], page: (f64, f64)) -> Option<PageRect> {
    let [x, y, width, height] = quad;
    if quad.iter().any(|n| !n.is_finite()) || width <= 0.0 || height <= 0.0 {
        return None;
    }
    let (left, top) = (x.max(0.0), y.max(0.0));
    let (right, bottom) = ((x + width).min(page.0), (y + height).min(page.1));
    if right <= left || bottom <= top {
        return None;
    }
    // every edge is inside the page here, so each cast is exact past the
    // rounding
    let (left, top) = (left.floor() as u32, top.floor() as u32);
    Some(PageRect::new(
        left,
        top,
        (right.ceil() as u32).saturating_sub(left),
        (bottom.ceil() as u32).saturating_sub(top),
    ))
}

/// Reads a JSON list into the first [`MAX_HINTS`] of its elements that are
/// lists of four numbers with something on a page this many pixels wide
/// and high, each held to it and named by its place in the list; every
/// other element is read past without being kept.
struct OnPage((f64, f64));

impl<'de> DeserializeSeed<'de> for OnPage {
    type Value = Vec<HintTarget>;
    fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Self::Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for OnPage {
    type Value = Vec<HintTarget>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a list")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut kept = Vec::new();
        let mut element = 0_usize;
        while kept.len() < MAX_HINTS {
            match seq.next_element::<Quad>()? {
                Some(Quad(quad)) => kept.extend(
                    quad.and_then(|quad| on_page(quad, self.0))
                        .map(|rect| HintTarget::new(element, rect)),
                ),
                None => return Ok(kept),
            }
            element = element.saturating_add(1);
        }
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(kept)
    }
}

/// A list of four numbers, `None` for any other value. Elements past the
/// fourth are read past.
struct Quad(Option<[f64; 4]>);

impl<'de> Deserialize<'de> for Quad {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct One;
        impl<'de> Visitor<'de> for One {
            type Value = Quad;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Quad, A::Error> {
                let mut quad = [0.0; 4];
                let mut whole = true;
                for slot in &mut quad {
                    match seq.next_element::<Number>()? {
                        Some(Number(Some(n))) => *slot = n,
                        Some(Number(None)) => whole = false,
                        None => return Ok(Quad(None)),
                    }
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Quad(whole.then_some(quad)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Quad, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Quad(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Quad, E> {
                Ok(Quad(None))
            }
            fn visit_i64<E>(self, _: i64) -> Result<Quad, E> {
                Ok(Quad(None))
            }
            fn visit_u64<E>(self, _: u64) -> Result<Quad, E> {
                Ok(Quad(None))
            }
            fn visit_f64<E>(self, _: f64) -> Result<Quad, E> {
                Ok(Quad(None))
            }
            fn visit_str<E>(self, _: &str) -> Result<Quad, E> {
                Ok(Quad(None))
            }
            fn visit_unit<E>(self) -> Result<Quad, E> {
                Ok(Quad(None))
            }
        }
        de.deserialize_any(One)
    }
}

/// A number, `None` for any other value.
struct Number(Option<f64>);

impl<'de> Deserialize<'de> for Number {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct One;
        impl<'de> Visitor<'de> for One {
            type Value = Number;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("any value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Number, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Number(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Number, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Number(None))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Number, E> {
                Ok(Number(None))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Number, E> {
                Ok(Number(Some(n as f64)))
            }
            fn visit_u64<E>(self, n: u64) -> Result<Number, E> {
                Ok(Number(Some(n as f64)))
            }
            fn visit_f64<E>(self, n: f64) -> Result<Number, E> {
                Ok(Number(Some(n)))
            }
            fn visit_str<E>(self, _: &str) -> Result<Number, E> {
                Ok(Number(None))
            }
            fn visit_unit<E>(self) -> Result<Number, E> {
                Ok(Number(None))
            }
        }
        de.deserialize_any(One)
    }
}
