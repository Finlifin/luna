//! Checked definition publication descriptors; operands remain ordinary code.
use super::*;
use nir::DeclarationId;

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Struct,
    Newtype,
    Enum,
}
impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Struct => "struct",
            Self::Newtype => "newtype",
            Self::Enum => "enum",
        })
    }
}
#[derive(Debug)]
pub struct Build<T = Term> {
    pub kind: Kind,
    pub output: T,
}
impl<T: fmt::Display> fmt::Display for Build<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "(definition-build {} (output {}))",
            self.kind, self.output
        )
    }
}

#[derive(Debug)]
pub struct LocalDef<T = Term> {
    pub template: DeclarationId,
    pub captures: Vec<(LocalId, Register)>,
    pub output: T,
}
impl<T: fmt::Display> fmt::Display for LocalDef<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(local-def-build {} (captures", self.template)?;
        for (local, register) in &self.captures {
            write!(f, " ({local} %{register})")?;
        }
        write!(f, ") (output {}))", self.output)
    }
}
