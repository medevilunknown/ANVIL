//! Types and the space their values need, mirroring compiler/layout.py.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use crate::ast::TypeNode;
use crate::modules::{EXPECT, FILE, STOP};

/// The largest value, in bytes. Two of them already exceed the usual stack.
pub const LIMIT: u64 = 1 << 28;
/// The most bytes that one call reads. Some systems refuse to move more than 2 GB at once.
pub const MOST_READ: i64 = 1 << 30;
/// How many arrays of any length and files one structure can own, those of the structures inside it included.
pub const MOST_OWNED: usize = 256;
/// The most cases of one enumeration.
pub const MOST_CASES: usize = 256;
/// The only function that is part of the language. It takes and gives an f64.
pub const SQUARE_ROOT: &str = "sqrt";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    I64,
    F64,
    U8,
    Bool,
    Str,
    /// The result of a function that returns nothing. It has no name in source.
    Unit,
    Array(Rc<Array>),
    /// An array of any length with these elements, for a variable, a parameter, a result or a field. A reference to it
    /// has the length. A register of this type owns the array: it was made with new and has to be freed once. A
    /// structure with such a field owns the array too, and is given away and freed as a whole.
    Any(Rc<Type>),
    /// A structure, by name.
    Struct(Rc<str>),
    /// An enumeration, by name. The IR only knows the numbers of its cases, as U8.
    Enum(Rc<str>),
    /// An open file: its number, and what it is open for. It is owned in the same way as an array of any length, and is
    /// closed instead of freed.
    File,
    /// A register that refers to a value. Only in the IR.
    Ref(Rc<Type>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Array {
    pub length: u32,
    pub element: Type,
}

impl Type {
    pub fn array_of(length: u32, element: Type) -> Type {
        Type::Array(Rc::new(Array { length, element }))
    }

    pub fn array(&self) -> Option<&Array> {
        if let Type::Array(array) = self { Some(array) } else { None }
    }

    /// The element type of an array of any length.
    pub fn any_length(&self) -> Option<&Type> {
        if let Type::Any(element) = self { Some(element) } else { None }
    }

    /// The element type of any array.
    pub fn element(&self) -> Option<&Type> {
        self.array().map(|array| &array.element).or(self.any_length())
    }

    /// What a register refers to.
    pub fn target(&self) -> Option<&Type> {
        if let Type::Ref(ty) = self { Some(ty) } else { None }
    }

    /// The type inside all arrays.
    pub fn innermost(&self) -> &Type {
        let mut ty = self;
        while let Type::Array(array) = ty {
            ty = &array.element;
        }
        ty
    }

    /// Whether values of the type have parts: an array, a structure or a file.
    pub fn is_composite(&self) -> bool {
        matches!(self, Type::Array(_) | Type::Any(_) | Type::Struct(_) | Type::File)
    }

    /// Whether values are held where their variable is. The elements of an array of any length are not.
    pub fn in_place(&self) -> bool {
        matches!(self, Type::Array(_) | Type::Struct(_) | Type::File)
    }

    /// The type of a register that refers to such a value.
    pub fn reference(self) -> Type {
        Type::Ref(Rc::new(self))
    }

    /// The type of the register that passes a value to a function.
    pub fn passed(&self) -> Type {
        if self.is_composite() { self.clone().reference() } else { self.clone() }
    }

    /// The simple type with this name.
    pub fn scalar(name: &str) -> Option<Type> {
        match name {
            "i64" => Some(Type::I64),
            "f64" => Some(Type::F64),
            "u8" => Some(Type::U8),
            "bool" => Some(Type::Bool),
            "str" => Some(Type::Str),
            _ => None,
        }
    }

    /// The type of a call with one value, as in sqrt(x), stop(status), expect(condition) or a conversion, if this is the name of one.
    pub fn built_in(name: &str) -> Option<Type> {
        match name {
            SQUARE_ROOT => Some(Type::F64),
            STOP | EXPECT => Some(Type::Unit),
            _ => Type::conversion(name),
        }
    }

    /// The type that a call with this name converts to, as in u8(n) and i64(b).
    pub fn conversion(name: &str) -> Option<Type> {
        Type::scalar(name).filter(|ty| ty.convertible().is_some())
    }

    /// The first type that can be converted to this one. An i64 can also be made from an f64.
    pub fn convertible(&self) -> Option<Type> {
        match self {
            Type::I64 => Some(Type::U8),
            Type::U8 | Type::F64 => Some(Type::I64),
            _ => None,
        }
    }

    /// Whether a call with the name of this type takes the other one.
    pub fn converts(&self, from: &Type) -> bool {
        self.convertible().as_ref() == Some(from) || (self, from) == (&Type::I64, &Type::F64)
    }

    /// The type in the IR, given the names of the enumerations. `parse` takes those for structures.
    pub fn in_ir(&self, enums: &HashSet<&str>) -> Type {
        match self {
            Type::Enum(_) => Type::U8,
            Type::Struct(name) if enums.contains(&**name) => Type::U8,
            Type::Array(array) => Type::array_of(array.length, array.element.in_ir(enums)),
            Type::Any(element) => Type::Any(element.in_ir(enums).into()),
            Type::Ref(ty) => ty.in_ir(enums).reference(),
            ty => ty.clone(),
        }
    }

    /// A type as written. Any other name is taken for a structure.
    pub fn parse(node: &TypeNode) -> Type {
        match node {
            TypeNode::Named(name) if name.text == FILE => Type::File,
            TypeNode::Named(name) => {
                Type::scalar(&name.text).unwrap_or_else(|| Type::Struct(name.text.as_str().into()))
            }
            TypeNode::Array { length: Some(length), element, .. } => Type::array_of(*length, Type::parse(element)),
            TypeNode::Array { length: None, element, .. } => Type::Any(Rc::new(Type::parse(element))),
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I64 => f.write_str("i64"),
            Type::F64 => f.write_str("f64"),
            Type::U8 => f.write_str("u8"),
            Type::Bool => f.write_str("bool"),
            Type::Str => f.write_str("str"),
            Type::Unit => f.write_str("unit"),
            Type::Array(array) => write!(f, "[{} of {}]", array.length, array.element),
            Type::Any(element) => write!(f, "[{element}]"),
            Type::Struct(name) | Type::Enum(name) => f.write_str(name),
            Type::File => f.write_str(FILE),
            Type::Ref(ty) => write!(f, "&{ty}"),
        }
    }
}

/// A finite f64 as C and JSON get it, without rounding: 1.5 is 0x1.8000000000000p+0.
pub fn hexadecimal(bits: u64) -> String {
    let sign = if bits >> 63 == 1 { "-" } else { "" };
    let rest = bits & ((1 << 52) - 1);
    match (bits >> 52 & 0x7ff) as i32 {
        0 => format!("{sign}0x0.{rest:013x}p{}", if rest == 0 { "+0" } else { "-1022" }),
        power => format!("{sign}0x1.{rest:013x}p{:+}", power - 1023),
    }
}

/// Bytes, alignment, and how many types are inside each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Measure {
    pub size: u64,
    pub align: u64,
    pub depth: usize,
}

/// What each structure needs.
pub type Sizes = HashMap<Rc<str>, Measure>;

/// Sizes stop growing at the largest number, which is far above the limit.
pub fn measure(ty: &Type, structs: &Sizes) -> Measure {
    let (size, align) = match ty {
        Type::I64 | Type::F64 => (8, 8),
        Type::U8 | Type::Bool | Type::Enum(_) => (1, 1),
        Type::File => (8, 4),
        // An address and a size. The elements of an array of any length are elsewhere.
        Type::Str | Type::Any(_) => (16, 8),
        Type::Array(array) => {
            let Measure { size, align, depth } = measure(&array.element, structs);
            return Measure { size: size.saturating_mul(array.length.into()), align, depth: depth + 1 };
        }
        Type::Struct(name) => return structs[name],
        Type::Unit | Type::Ref(_) => unreachable!("only values are measured"),
    };
    Measure { size, align, depth: 0 }
}

/// The numbers of the fields that lead to an array or a file inside a value.
pub type Way = Vec<usize>;

/// The ways to the arrays and files that each structure owns, for those that own any.
pub type Owned = HashMap<Rc<str>, Vec<Way>>;

/// The ways to the arrays and files that a value owns.
pub fn owned_parts<'a>(ty: &Type, structs: &'a Owned) -> &'a [Way] {
    const WHOLE: &[Way] = &[Vec::new()];
    match ty {
        Type::Any(_) | Type::File => WHOLE,
        Type::Struct(name) => structs.get(name).map_or(&[], |ways| ways),
        _ => &[],
    }
}

/// The same for every structure that owns something, given the types of the fields of each.
pub fn owned_by(fields: &HashMap<Rc<str>, Vec<&Type>>) -> Owned {
    fn visit(name: &Rc<str>, fields: &HashMap<Rc<str>, Vec<&Type>>, found: &mut Owned) {
        if found.contains_key(name) {
            return;
        }
        let mut ways = Vec::new();
        for (number, ty) in fields[name].iter().enumerate() {
            if let Type::Struct(inner) = ty {
                visit(inner, fields, found);
            }
            ways.extend(owned_parts(ty, found).iter().map(|way| [&[number], &way[..]].concat()));
        }
        found.insert(name.clone(), ways);
    }
    let mut found = Owned::new();
    fields.keys().for_each(|name| visit(name, fields, &mut found));
    found.retain(|_, ways| !ways.is_empty());
    found
}

/// Whether each array and file that a value owns is a file.
pub fn files(ty: &Type, fields: &HashMap<Rc<str>, Vec<&Type>>, owned: &Owned) -> Vec<bool> {
    let is_file = |way: &Way| {
        let mut inner = ty;
        for number in way {
            let Type::Struct(name) = inner else { unreachable!("only a structure has a field") };
            inner = fields[name][*number];
        }
        *inner == Type::File
    };
    owned_parts(ty, owned).iter().map(is_file).collect()
}

/// Measure every structure, given the types of the fields of each. The checker has limited how deep they go.
pub fn measure_all(fields: &HashMap<Rc<str>, Vec<&Type>>) -> Sizes {
    fn visit(name: &Rc<str>, fields: &HashMap<Rc<str>, Vec<&Type>>, found: &mut Sizes) {
        if found.contains_key(name) {
            return;
        }
        for ty in &fields[name] {
            if let Type::Struct(inner) = ty.innermost() {
                visit(inner, fields, found);
            }
        }
        let measure = measure_struct(fields[name].iter().copied(), found);
        found.insert(name.clone(), measure);
    }
    let mut found = Sizes::new();
    fields.keys().for_each(|name| visit(name, fields, &mut found));
    found
}

/// Places for the fields of all cases, given the types of the fields of each: the types of the places, and the place
/// of each field of each case. A value has only one case, so cases share the places of the same type. The number of
/// the case comes before them.
pub fn shared(cases: &[Vec<Type>]) -> (Vec<Type>, Vec<Vec<usize>>) {
    let mut types = vec![Type::U8];
    let mut places = Vec::new();
    for fields in cases {
        let mut taken = Vec::new();
        for ty in fields {
            let free = (1..types.len()).find(|n| types[*n] == *ty && !taken.contains(n));
            taken.push(free.unwrap_or(types.len()));
            if free.is_none() {
                types.push(ty.clone());
            }
        }
        places.push(taken);
    }
    (types, places)
}

/// A structure with fields of these types, laid out in order as in C.
pub fn measure_struct<'a>(types: impl Iterator<Item = &'a Type>, structs: &Sizes) -> Measure {
    let mut whole = Measure { size: 0, align: 1, depth: 0 };
    for ty in types {
        let field = measure(ty, structs);
        whole.size = whole.size.next_multiple_of(field.align).saturating_add(field.size);
        whole.align = whole.align.max(field.align);
        whole.depth = whole.depth.max(field.depth);
    }
    Measure { size: whole.size.next_multiple_of(whole.align), depth: whole.depth + 1, ..whole }
}
