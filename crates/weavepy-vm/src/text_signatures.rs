//! The signatures that `inspect.signature` reads from the native functions,
//! as CPython's have them. `tools/gen_text_signatures.py` writes the file.

use crate::object::{BuiltinFn, Object};
use crate::sync::{Rc, Weak};
use crate::types::TypeObject;

/// Sorted lines, each a module, a qualified name, and the signature. (One
/// text: a table of strings would be relocated at every start.)
static LINES: &str = include_str!("text_signatures.txt");

/// The signature in the line of `name`.
fn line(name: &str) -> Option<&'static str> {
    let mut rest = LINES;
    // The line that begins at or before the middle, until it's found.
    while !rest.is_empty() {
        let middle = rest[..rest.len() / 2].rfind('\n').map_or(0, |i| i + 1);
        let end = rest[middle..]
            .find('\n')
            .map_or(rest.len(), |i| middle + i + 1);
        let this = &rest[middle..end];
        let (key, _) = this.split_at(this.find('(')?);
        match name.cmp(key) {
            std::cmp::Ordering::Equal => return Some(this[key.len()..].trim_end()),
            std::cmp::Ordering::Less => rest = &rest[..middle],
            std::cmp::Ordering::Greater => rest = &rest[end..],
        }
    }
    None
}

/// The signature of the method `name` that the class `t` has itself.
pub(crate) fn of_method(t: &TypeObject, name: &str) -> Option<&'static str> {
    let class = t.qualified_display_name();
    let module = if class.contains('.') { "" } else { "builtins." };
    line(&format!("{module}{class}.{name}"))
        // (`random.Random`'s own are those of `_random.Random`.)
        .or_else(|| line(&format!("_{class}.{name}")))
        .or_else(|| {
            (name.starts_with("__") && name.ends_with("__"))
                .then(|| line(&format!("*.{name}")))
                .flatten()
        })
}

/// The signature of the function `name` of a module.
fn of_module_function(module: &str, name: &str) -> Option<&'static str> {
    line(&format!("{module}.{name}")).or_else(|| match module {
        // (Named by the module that shows them.)
        "os" | "_weave_posix" => line(&format!("posix.{name}")),
        "operator" | "bisect" | "heapq" | "functools" | "collections" | "socket" | "signal"
        | "ssl" | "codecs" | "csv" | "struct" | "locale" | "queue" | "tracemalloc" | "hashlib"
        | "pickle" | "warnings" | "thread" | "json" | "statistics" => {
            line(&format!("_{module}.{name}"))
        }
        _ => None,
    })
}

/// The signature of the native function `f`, whose name is `name`.
pub(crate) fn of_function(f: &Object, name: &str) -> Option<&'static str> {
    if let Some(m) = crate::descr_registry::lookup(f) {
        return of_method(&m.objclass, &m.name);
    }
    if let Some(module) = crate::descr_registry::module_of(f) {
        if let Some(found) = of_module_function(module, name) {
            return Some(found);
        }
    }
    searched(f, || match owner(f) {
        Some((class, name)) => of_method(&class, &name),
        None => of_module_function("builtins", name),
    })
}

/// What `search` finds for `f`, remembered: it goes through every class, and
/// a program that asks about a function (pickling one does, for its
/// `__self__`) asks again.
fn searched(f: &Object, search: impl FnOnce() -> Option<&'static str>) -> Option<&'static str> {
    const MOST: usize = 256;
    type Seen = std::collections::HashMap<usize, (Weak<BuiltinFn>, Option<&'static str>)>;
    thread_local! {
        static SEEN: std::cell::RefCell<Seen> = std::cell::RefCell::default();
    }
    let Object::Builtin(b) = f else {
        return search();
    };
    // (The weak reference keeps the address from another function.)
    let key = Rc::as_ptr(b) as usize;
    let seen = SEEN.try_with(|s| Some(s.try_borrow().ok()?.get(&key)?.1));
    if let Ok(Some(found)) = seen {
        return found;
    }
    let found = search();
    let _ = SEEN.try_with(|s| {
        if let Ok(mut seen) = s.try_borrow_mut() {
            if seen.len() >= MOST {
                seen.clear();
            }
            seen.insert(key, (Rc::downgrade(b), found));
        }
    });
    found
}

/// The class that has the native function `f`, and under which name.
fn owner(f: &Object) -> Option<(Rc<TypeObject>, String)> {
    let is_it = |v: &Object| match v {
        Object::Builtin(_) => v.is_same(f),
        Object::ClassMethod(m) | Object::StaticMethod(m) => m.func().is_same(f),
        _ => false,
    };
    let mut queue = vec![crate::builtin_types::builtin_types().object_.clone()];
    let mut seen = std::collections::HashSet::new();
    while let Some(t) = queue.pop() {
        if !seen.insert(Rc::as_ptr(&t) as usize) {
            continue;
        }
        for (k, v) in t.dict.borrow().iter() {
            if is_it(v) {
                if let Object::Str(name) = &k.0 {
                    return Some((t.clone(), name.to_string()));
                }
            }
        }
        queue.extend(t.subclasses());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{line, LINES};

    #[test]
    fn every_line_is_found() {
        let mut last = "";
        for l in LINES.lines() {
            let (name, signature) = l.split_at(l.find('(').unwrap());
            assert!(last < name, "{last} {name}");
            assert_eq!(line(name), Some(signature));
            last = name;
        }
        assert_eq!(line("math.sin2"), None);
        assert_eq!(line(""), None);
        assert_eq!(line("zzz"), None);
    }
}
