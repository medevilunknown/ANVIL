# Compiler boundaries

1. The driver reads a UTF-8 .mend file. The parser preserves source offsets for diagnostics and checks declarations before any native command.
2. The current intermediate representation is a tuple of byte strings in print order. Binding resolution is complete by this point. No variable storage is needed at runtime.
3. The emitter produces C11 using numeric byte escapes and explicit lengths. This preserves embedded zero bytes and prevents source strings from becoming C syntax.
4. Build and run pass C to the host compiler through standard input. Run uses a temporary executable. Build retains the binary under build/.

## Next experiment

Preserve the source range of each print in a typed instruction. Produce a dump showing which instruction causes I/O. Keep output identical across the old and new representations. Test syntax errors and empty bodies before adding another instruction.

## Longer term

Measure the C route before adding a direct LLVM backend. Compare correctness, compilation time, binary size and peak memory. Keep backend-specific details outside the language grammar. Unknown foreign effects must stay visible. Language adapters require a documented ABI and lifetime policy. No resource safety or device support is claimed by this bootstrap.
