//! Optional content: which parts of a page a reader does not show.
use crate::tokens::{self, Token};
use crate::{dict, resolve};
use lopdf::{Dictionary, Document as Pdf, Object, ObjectId};
use std::collections::HashSet;

/// The marked content around the current place, across the forms it was entered through.
pub(crate) struct Layers {
    off: HashSet<ObjectId>,
    /// For each open marked content, whether it is a hidden layer.
    open: Vec<bool>,
}

impl Layers {
    /// The layers that the default configuration of `pdf` turns off.
    pub(crate) fn new(pdf: &Pdf) -> Self {
        let off = pdf
            .catalog()
            .ok()
            .and_then(|root| entry(pdf, root, b"OCProperties"))
            .and_then(|properties| {
                let config = entry(pdf, properties, b"D")?;
                let mut off: HashSet<_> = ids(pdf, config, b"OFF").collect();
                let base = config.get(b"BaseState").ok().and_then(|state| state.as_name().ok());
                if base == Some(b"OFF".as_slice()) {
                    off.extend(ids(pdf, properties, b"OCGs"));
                    for on in ids(pdf, config, b"ON") {
                        off.remove(&on);
                    }
                }
                Some(off)
            })
            .unwrap_or_default();
        Self { off, open: Vec::new() }
    }

    pub(crate) fn hidden(&self) -> bool {
        self.open.contains(&true)
    }

    pub(crate) fn depth(&self) -> usize {
        self.open.len()
    }

    /// Operands of `BMC` or `BDC`.
    pub(crate) fn open(&mut self, pdf: &Pdf, resources: &Object, args: &[Token]) {
        self.open.push(!self.off.is_empty() && self.is_hidden_layer(pdf, resources, args));
    }

    /// `EMC`; what was open before the current stream, `outside`, is not its to close.
    pub(crate) fn close(&mut self, outside: usize) {
        if self.open.len() > outside {
            self.open.pop();
        }
    }

    pub(crate) fn leave(&mut self, outside: usize) {
        self.open.truncate(outside);
    }

    fn is_hidden_layer(&self, pdf: &Pdf, resources: &Object, args: &[Token]) -> bool {
        let [tag, name] = args else { return false };
        if tag.name().ok().is_none_or(|tag| tokens::decode_name(tag) != "OC") {
            return false;
        }
        let Ok(name) = name.name() else { return false };
        let name = tokens::decode_name(name);
        dict(pdf, resources)
            .ok()
            .and_then(|resources| entry(pdf, resources, b"Properties"))
            .and_then(|properties| properties.get(name.as_bytes()).ok())
            .is_some_and(|layer| self.is_off(pdf, layer))
    }

    /// Whether a group or a membership dictionary (by its policy `P`) is not shown.
    fn is_off(&self, pdf: &Pdf, layer: &Object) -> bool {
        if layer.as_reference().is_ok_and(|id| self.off.contains(&id)) {
            return true;
        }
        let Ok(layer) = dict(pdf, layer) else { return false };
        let groups: Vec<bool> = ids(pdf, layer, b"OCGs").map(|id| self.off.contains(&id)).collect();
        if groups.is_empty() {
            return false;
        }
        match layer.get(b"P").ok().and_then(|policy| policy.as_name().ok()) {
            Some(b"AllOn") => groups.contains(&true),
            Some(b"AnyOff") => !groups.contains(&true),
            Some(b"AllOff") => groups.contains(&false),
            _ => !groups.contains(&false),
        }
    }
}

fn entry<'a>(pdf: &'a Pdf, of: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    dict(pdf, of.get(key).ok()?).ok()
}

/// The references under `key`: an array of them, or only one.
fn ids<'a>(pdf: &'a Pdf, of: &'a Dictionary, key: &[u8]) -> impl Iterator<Item = ObjectId> + use<'a> {
    let value = of.get(key).ok();
    let several = value.and_then(|value| resolve(pdf, value).ok()).and_then(|value| value.as_array().ok());
    let one = value.filter(|_| several.is_none());
    several.into_iter().flatten().chain(one).filter_map(|value| value.as_reference().ok())
}
