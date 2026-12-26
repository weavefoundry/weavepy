//! Native pass of `ast._validate`'s semantic checks (CPython's
//! `_PyAST_Validate`) over a tree `ast_validate` has already found to have
//! ordinary fields.
//!
//! Like that check it only affirms: a node class of the program's own, an
//! unusual field value, or anything the Python validator would raise for
//! answers false, and the Python code then runs and reports. It calls no
//! Python code, so nodes and lists are read through plain borrows.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use crate::error::RuntimeError;
use crate::fasthash::ObjectIdHasher;
use crate::object::{DictData, LeafNameProbe, Object};
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};

macro_rules! kinds {
    ($($name:ident)*) => {
        /// The node classes the checks tell apart.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Kind { $($name,)* }

        impl Kind {
            fn named(name: &str) -> Option<Kind> {
                match name {
                    $(stringify!($name) => Some(Kind::$name),)*
                    _ => None,
                }
            }
        }
    };
}

kinds! {
    Module Interactive Expression FunctionType
    FunctionDef AsyncFunctionDef ClassDef Return Delete Assign AugAssign
    AnnAssign For AsyncFor While If With AsyncWith Match Raise Try TryStar
    Assert Import ImportFrom Global Nonlocal Expr Pass Break Continue TypeAlias
    BoolOp BinOp UnaryOp Lambda IfExp Dict Set ListComp SetComp GeneratorExp
    DictComp Yield YieldFrom Await Compare Call Constant JoinedStr
    FormattedValue TemplateStr Interpolation Attribute Subscript Starred Slice
    List Tuple Name NamedExpr
    MatchValue MatchSingleton MatchSequence MatchMapping MatchClass MatchStar
    MatchAs MatchOr
    TypeVar ParamSpec TypeVarTuple
    Load Store Del
    USub Add Sub
}

const NONE: &Object = &Object::None;
/// How deep a constant's tuples may nest here.
const MAX_CONSTANT_DEPTH: usize = 64;

struct Checker<'a> {
    types: &'a DictData,
    seen: HashMap<*const TypeObject, Option<Kind>, BuildHasherDefault<ObjectIdHasher>>,
}

/// One node with its attributes borrowed.
struct Node<'n> {
    inst: &'n PyInstance,
    dict: Option<crate::sync::Ref<'n, DictData>>,
}

impl Node<'_> {
    /// An attribute; None when only the class's None default answers.
    fn get(&self, name: &str) -> Option<&Object> {
        if let Some(dict) = &self.dict {
            let probe = LeafNameProbe::new(name, crate::object::py_str_hash(name));
            if let Some(value) = dict.get(&probe) {
                return Some(value);
            }
            if probe.saw_exotic() {
                return None;
            }
        }
        matches!(self.inst.cls().lookup(name), Some(Object::None)).then_some(NONE)
    }

    fn list(&self, name: &str) -> Option<crate::sync::Ref<'_, Vec<Object>>> {
        match self.get(name)? {
            Object::List(items) => Some(items.borrow()),
            _ => None,
        }
    }

    /// A list field that mustn't be empty.
    fn full_list(&self, name: &str) -> Option<crate::sync::Ref<'_, Vec<Object>>> {
        self.list(name).filter(|items| !items.is_empty())
    }
}

fn identifier(value: &Object) -> Option<()> {
    match value {
        Object::Str(name) => (!matches!(&**name, "None" | "True" | "False")).then_some(()),
        _ => None,
    }
}

fn capture(value: &Object) -> Option<()> {
    match value {
        Object::Str(name) if &**name == "_" => None,
        _ => identifier(value),
    }
}

fn constant(value: &Object, depth: usize) -> Option<()> {
    if depth > MAX_CONSTANT_DEPTH {
        return None;
    }
    match value {
        Object::None
        | Object::Bool(_)
        | Object::Int(_)
        | Object::Long(_)
        | Object::Float(_)
        | Object::Complex(_)
        | Object::Str(_)
        | Object::WStr(_)
        | Object::Bytes(_) => Some(()),
        Object::Tuple(items) => items.iter().try_for_each(|item| constant(item, depth + 1)),
        Object::FrozenSet(items) => items
            .iter()
            .try_for_each(|item| constant(&item.0, depth + 1)),
        Object::Instance(inst) => Rc::ptr_eq(
            &inst.cls(),
            &crate::builtin_types::builtin_types().ellipsis_,
        )
        .then_some(()),
        _ => None,
    }
}

fn number(value: &Object) -> bool {
    matches!(
        value,
        Object::Int(_) | Object::Long(_) | Object::Float(_) | Object::Complex(_)
    )
}

impl Checker<'_> {
    fn kind(&mut self, inst: &PyInstance) -> Option<Kind> {
        let cls = inst.cls();
        let types = self.types;
        *self.seen.entry(Rc::as_ptr(&cls)).or_insert_with(|| {
            let kind = Kind::named(&cls.name)?;
            let probe = LeafNameProbe::new(&cls.name, crate::object::py_str_hash(&cls.name));
            match types.get(&probe) {
                Some(Object::Type(known)) if Rc::ptr_eq(known, &cls) => Some(kind),
                _ => None,
            }
        })
    }

    fn open<'n>(&mut self, value: &'n Object) -> Option<(Kind, Node<'n>)> {
        let Object::Instance(inst) = value else {
            return None;
        };
        let kind = self.kind(inst)?;
        let dict = inst.dict.get().map(|dict| dict.borrow());
        Some((kind, Node { inst, dict }))
    }

    fn kind_of(&mut self, value: &Object) -> Option<Kind> {
        match value {
            Object::Instance(inst) => self.kind(inst),
            _ => None,
        }
    }

    fn exprs(&mut self, items: &[Object], ctx: Kind, null_ok: bool) -> Option<()> {
        for item in items {
            if matches!(item, Object::None) {
                if null_ok {
                    continue;
                }
                return None;
            }
            self.expr(item, ctx)?;
        }
        Some(())
    }

    fn optional(&mut self, value: &Object, ctx: Kind) -> Option<()> {
        match value {
            Object::None => Some(()),
            value => self.expr(value, ctx),
        }
    }

    fn stmts(&mut self, items: &[Object]) -> Option<()> {
        items.iter().try_for_each(|item| self.stmt(item))
    }

    fn keywords(&mut self, items: &[Object]) -> Option<()> {
        for item in items {
            self.expr(fields(item)?.get("value")?, Kind::Load)?;
        }
        Some(())
    }

    fn arguments(&mut self, value: &Object) -> Option<()> {
        let args = fields(value)?;
        let mut counts = [0usize; 3];
        for (count, group) in counts.iter_mut().zip(["posonlyargs", "args", "kwonlyargs"]) {
            let group = args.list(group)?;
            *count = group.len();
            for arg in group.iter() {
                self.optional(fields(arg)?.get("annotation")?, Kind::Load)?;
            }
        }
        for one in ["vararg", "kwarg"] {
            let one = args.get(one)?;
            if !matches!(one, Object::None) {
                self.optional(fields(one)?.get("annotation")?, Kind::Load)?;
            }
        }
        let defaults = args.list("defaults")?;
        let kw_defaults = args.list("kw_defaults")?;
        if defaults.len() > counts[0] + counts[1] || kw_defaults.len() != counts[2] {
            return None;
        }
        self.exprs(&defaults, Kind::Load, false)?;
        self.exprs(&kw_defaults, Kind::Load, true)
    }

    fn comprehension(&mut self, node: &Node<'_>) -> Option<()> {
        for item in node.full_list("generators")?.iter() {
            let comp = fields(item)?;
            self.expr(comp.get("target")?, Kind::Store)?;
            self.expr(comp.get("iter")?, Kind::Load)?;
            self.exprs(&comp.list("ifs")?, Kind::Load, false)?;
        }
        Some(())
    }

    fn type_params(&mut self, items: &[Object]) -> Option<()> {
        for item in items {
            let (kind, node) = self.open(item)?;
            match kind {
                Kind::TypeVar => self.optional(node.get("bound")?, Kind::Load)?,
                Kind::ParamSpec | Kind::TypeVarTuple => {}
                _ => return None,
            }
            self.optional(node.get("default_value")?, Kind::Load)?;
        }
        Some(())
    }

    fn expr(&mut self, value: &Object, ctx: Kind) -> Option<()> {
        #[allow(clippy::enum_glob_use)]
        use Kind::*;
        let (kind, node) = self.open(value)?;
        if matches!(kind, Attribute | Subscript | Starred | Name | List | Tuple) {
            if self.kind_of(node.get("ctx")?)? != ctx {
                return None;
            }
        } else if ctx != Load {
            return None;
        }
        match kind {
            BoolOp => {
                let values = node.list("values")?;
                if values.len() < 2 {
                    return None;
                }
                self.exprs(&values, Load, false)
            }
            BinOp => {
                self.expr(node.get("left")?, Load)?;
                self.expr(node.get("right")?, Load)
            }
            UnaryOp => self.expr(node.get("operand")?, Load),
            Lambda => {
                self.arguments(node.get("args")?)?;
                self.expr(node.get("body")?, Load)
            }
            IfExp => {
                self.expr(node.get("test")?, Load)?;
                self.expr(node.get("body")?, Load)?;
                self.expr(node.get("orelse")?, Load)
            }
            Dict => {
                let keys = node.list("keys")?;
                let values = node.list("values")?;
                if keys.len() != values.len() {
                    return None;
                }
                self.exprs(&keys, Load, true)?;
                self.exprs(&values, Load, false)
            }
            Set => self.exprs(&node.list("elts")?, Load, false),
            ListComp | SetComp | GeneratorExp => {
                self.comprehension(&node)?;
                self.expr(node.get("elt")?, Load)
            }
            DictComp => {
                self.comprehension(&node)?;
                self.expr(node.get("key")?, Load)?;
                self.expr(node.get("value")?, Load)
            }
            Yield => self.optional(node.get("value")?, Load),
            YieldFrom | Await | Attribute | NamedExpr => self.expr(node.get("value")?, Load),
            Compare => {
                let comparators = node.full_list("comparators")?;
                if comparators.len() != node.list("ops")?.len() {
                    return None;
                }
                self.expr(node.get("left")?, Load)?;
                self.exprs(&comparators, Load, false)
            }
            Call => {
                self.expr(node.get("func")?, Load)?;
                self.exprs(&node.list("args")?, Load, false)?;
                self.keywords(&node.list("keywords")?)
            }
            Constant => constant(node.get("value")?, 0),
            JoinedStr | TemplateStr => self.exprs(&node.list("values")?, Load, false),
            FormattedValue | Interpolation => {
                self.expr(node.get("value")?, Load)?;
                self.optional(node.get("format_spec")?, Load)
            }
            Subscript => {
                self.expr(node.get("slice")?, Load)?;
                self.expr(node.get("value")?, Load)
            }
            Starred => self.expr(node.get("value")?, ctx),
            Slice => {
                for part in ["lower", "upper", "step"] {
                    self.optional(node.get(part)?, Load)?;
                }
                Some(())
            }
            List | Tuple => self.exprs(&node.list("elts")?, ctx, false),
            Name => identifier(node.get("id")?),
            _ => None,
        }
    }

    fn match_value(&mut self, value: &Object) -> Option<()> {
        self.expr(value, Kind::Load)?;
        let (kind, node) = self.open(value)?;
        let good = match kind {
            Kind::Attribute => true,
            Kind::Constant => match node.get("value")? {
                Object::Str(_) | Object::WStr(_) | Object::Bytes(_) => true,
                value => number(value),
            },
            Kind::UnaryOp => {
                self.kind_of(node.get("op")?)? == Kind::USub && {
                    let (kind, operand) = self.open(node.get("operand")?)?;
                    kind == Kind::Constant && number(operand.get("value")?)
                }
            }
            Kind::BinOp => {
                let op = self.kind_of(node.get("op")?)?;
                let (kind, right) = self.open(node.get("right")?)?;
                if matches!(op, Kind::Add | Kind::Sub)
                    && kind == Kind::Constant
                    && matches!(right.get("value")?, Object::Complex(_))
                {
                    return self.match_value(node.get("left")?);
                }
                false
            }
            _ => false,
        };
        good.then_some(())
    }

    fn patterns(&mut self, items: &[Object], star_ok: bool) -> Option<()> {
        items
            .iter()
            .try_for_each(|item| self.pattern(item, star_ok))
    }

    fn pattern(&mut self, value: &Object, star_ok: bool) -> Option<()> {
        let (kind, node) = self.open(value)?;
        match kind {
            Kind::MatchValue => self.match_value(node.get("value")?),
            Kind::MatchSingleton => {
                matches!(node.get("value")?, Object::None | Object::Bool(_)).then_some(())
            }
            Kind::MatchSequence => self.patterns(&node.list("patterns")?, true),
            Kind::MatchMapping => {
                let keys = node.list("keys")?;
                let patterns = node.list("patterns")?;
                if keys.len() != patterns.len() {
                    return None;
                }
                match node.get("rest")? {
                    Object::None => {}
                    rest => capture(rest)?,
                }
                for key in keys.iter() {
                    let (kind, constant) = self.open(key)?;
                    if kind == Kind::Constant
                        && matches!(constant.get("value")?, Object::None | Object::Bool(_))
                    {
                        continue;
                    }
                    self.match_value(key)?;
                }
                self.patterns(&patterns, false)
            }
            Kind::MatchClass => {
                let names = node.list("kwd_attrs")?;
                let keyword = node.list("kwd_patterns")?;
                if names.len() != keyword.len() {
                    return None;
                }
                let cls = node.get("cls")?;
                self.expr(cls, Kind::Load)?;
                self.dotted_name(cls)?;
                names.iter().try_for_each(identifier)?;
                self.patterns(&node.list("patterns")?, false)?;
                self.patterns(&keyword, false)
            }
            Kind::MatchStar if star_ok => match node.get("name")? {
                Object::None => Some(()),
                name => capture(name),
            },
            Kind::MatchAs => {
                let pattern = node.get("pattern")?;
                match node.get("name")? {
                    Object::None => return matches!(pattern, Object::None).then_some(()),
                    name => capture(name)?,
                }
                match pattern {
                    Object::None => Some(()),
                    pattern => self.pattern(pattern, false),
                }
            }
            Kind::MatchOr => {
                let patterns = node.list("patterns")?;
                if patterns.len() < 2 {
                    return None;
                }
                self.patterns(&patterns, false)
            }
            _ => None,
        }
    }

    fn dotted_name(&mut self, value: &Object) -> Option<()> {
        let (kind, node) = self.open(value)?;
        match kind {
            Kind::Name => Some(()),
            Kind::Attribute => self.dotted_name(node.get("value")?),
            _ => None,
        }
    }

    fn stmt(&mut self, value: &Object) -> Option<()> {
        #[allow(clippy::enum_glob_use)]
        use Kind::*;
        let (kind, node) = self.open(value)?;
        match kind {
            FunctionDef | AsyncFunctionDef => {
                self.stmts(&node.full_list("body")?)?;
                self.type_params(&node.list("type_params")?)?;
                self.arguments(node.get("args")?)?;
                self.exprs(&node.list("decorator_list")?, Load, false)?;
                self.optional(node.get("returns")?, Load)
            }
            ClassDef => {
                self.stmts(&node.full_list("body")?)?;
                self.type_params(&node.list("type_params")?)?;
                self.exprs(&node.list("bases")?, Load, false)?;
                self.keywords(&node.list("keywords")?)?;
                self.exprs(&node.list("decorator_list")?, Load, false)
            }
            Return => self.optional(node.get("value")?, Load),
            Delete => self.exprs(&node.full_list("targets")?, Del, false),
            Assign => {
                self.exprs(&node.full_list("targets")?, Store, false)?;
                self.expr(node.get("value")?, Load)
            }
            AugAssign => {
                self.expr(node.get("target")?, Store)?;
                self.expr(node.get("value")?, Load)
            }
            AnnAssign => {
                let target = node.get("target")?;
                match node.get("simple")? {
                    Object::Int(0) | Object::Bool(false) => {}
                    Object::Int(_) | Object::Bool(true) => {
                        if self.kind_of(target)? != Name {
                            return None;
                        }
                    }
                    _ => return None,
                }
                self.expr(target, Store)?;
                self.optional(node.get("value")?, Load)?;
                self.expr(node.get("annotation")?, Load)
            }
            For | AsyncFor => {
                self.expr(node.get("target")?, Store)?;
                self.expr(node.get("iter")?, Load)?;
                self.stmts(&node.full_list("body")?)?;
                self.stmts(&node.list("orelse")?)
            }
            While | If => {
                self.expr(node.get("test")?, Load)?;
                self.stmts(&node.full_list("body")?)?;
                self.stmts(&node.list("orelse")?)
            }
            With | AsyncWith => {
                for item in node.full_list("items")?.iter() {
                    let item = fields(item)?;
                    self.expr(item.get("context_expr")?, Load)?;
                    self.optional(item.get("optional_vars")?, Store)?;
                }
                self.stmts(&node.full_list("body")?)
            }
            Match => {
                self.expr(node.get("subject")?, Load)?;
                for case in node.full_list("cases")?.iter() {
                    let case = fields(case)?;
                    self.pattern(case.get("pattern")?, false)?;
                    self.optional(case.get("guard")?, Load)?;
                    self.stmts(&case.full_list("body")?)?;
                }
                Some(())
            }
            Raise => {
                let cause = node.get("cause")?;
                match node.get("exc")? {
                    Object::None => matches!(cause, Object::None).then_some(()),
                    exc => {
                        self.expr(exc, Load)?;
                        self.optional(cause, Load)
                    }
                }
            }
            Try | TryStar => {
                self.stmts(&node.full_list("body")?)?;
                let handlers = node.list("handlers")?;
                let orelse = node.list("orelse")?;
                let finalbody = node.list("finalbody")?;
                if handlers.is_empty() && (finalbody.is_empty() || !orelse.is_empty()) {
                    return None;
                }
                for handler in handlers.iter() {
                    let handler = fields(handler)?;
                    self.optional(handler.get("type")?, Load)?;
                    self.stmts(&handler.full_list("body")?)?;
                }
                self.stmts(&orelse)?;
                self.stmts(&finalbody)
            }
            Assert => {
                self.expr(node.get("test")?, Load)?;
                self.optional(node.get("msg")?, Load)
            }
            ImportFrom => {
                if !matches!(node.get("level")?, Object::None | Object::Int(0..)) {
                    return None;
                }
                node.full_list("names").map(drop)
            }
            Import | Global | Nonlocal => node.full_list("names").map(drop),
            Expr => self.expr(node.get("value")?, Load),
            Pass | Break | Continue => Some(()),
            TypeAlias => {
                self.expr(node.get("name")?, Store)?;
                self.type_params(&node.list("type_params")?)?;
                self.expr(node.get("value")?, Load)
            }
            _ => None,
        }
    }

    fn root(&mut self, tree: &Object) -> Option<()> {
        let (kind, node) = self.open(tree)?;
        match kind {
            Kind::Module | Kind::Interactive => self.stmts(&node.list("body")?),
            Kind::Expression => self.expr(node.get("body")?, Kind::Load),
            Kind::FunctionType => {
                self.exprs(&node.list("argtypes")?, Kind::Load, false)?;
                self.expr(node.get("returns")?, Kind::Load)
            }
            _ => None,
        }
    }
}

/// A helper node (an argument, a keyword, a handler) by its fields alone,
/// as the Python validator reads one.
fn fields(value: &Object) -> Option<Node<'_>> {
    let Object::Instance(inst) = value else {
        return None;
    };
    let dict = inst.dict.get().map(|dict| dict.borrow());
    Some(Node { inst, dict })
}

/// `_ast._validate_nodes(tree, node_types)`: whether the tree passes. Asked
/// only of a tree `_validate_fields` affirmed, which has no cycle and is no
/// deeper than its limit.
pub(super) fn validate_nodes(args: &[Object]) -> Result<Object, RuntimeError> {
    let [tree, Object::Dict(types)] = args else {
        return Ok(Object::Bool(false));
    };
    if crate::gil::free_threading_enabled() || crate::object::exotic_str_keys_possible() {
        return Ok(Object::Bool(false));
    }
    let types: &Rc<RefCell<DictData>> = types;
    let types = types.borrow();
    let mut checker = Checker {
        types: &types,
        seen: HashMap::default(),
    };
    Ok(Object::Bool(checker.root(tree).is_some()))
}
