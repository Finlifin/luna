# machine_code

A bounded x86-64 assembler for compiler-generated integer functions. The
typed `Instruction` model supports register-to-register `mov`, `add`, `sub`,
`cmp`, `xor`, two-operand `imul`, `ret`, and near `call` and `jmp`. The codec
uses REX.W and all sixteen 64-bit general registers. `Instruction.decode`
reads one instruction in this subset. Use its `size()` to advance.

```flurry
use machine_code.{Assembler, CodeErr}
use std.prelude.*;

fn combine(storage: Slice<u8>) -> !CodeErr usize {
    let out = Assembler.new(storage);
    out.assemble("mov rax, rdi\nadd rax, rsi\nret")!;
    out.position()
}
```

The parser accepts lowercase Intel register syntax with a space after the
mnemonic. Near branch operands are signed decimal displacements. For a
symbolic destination, keep the `Fixup` returned by `branch(kind)` alongside
the compiler's symbol ID. Call `relocate(fixup, section_base, target)` on
the same assembler after layout. The patch checks the opcode, bounds, PC
overflow and signed 32-bit range. A failing instruction leaves earlier
instructions intact. The caller supplies the storage and tracks labels.
Memory operands, vector instructions and instruction execution are outside
this package.

## Verification

```sh
mkdir -p target
luna test packages/machine_code --sysroot library
luna run packages/machine_code/examples/assemble --sysroot library
llvm-mc -triple=x86_64-linux-gnu -filetype=obj packages/machine_code/tests/ordinary.s -o target/reference.o
llvm-objcopy --dump-section .text=target/reference.bin target/reference.o
cmp target/reference.bin target/integer.bin
```

The public example emits two ordinary arithmetic functions. The native
tests also round-trip every register pair for each supported binary operation
and check both signed limits of rel32.
