//! Emit portable C11 from validated IR, mirroring compiler/emit_c.py byte for byte.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use crate::effects::Effect;
use crate::ir::{self, BinaryOp, Constant, End, Extern, Function, Instruction, Module, Op, Register, Slot};
use crate::layout::{hexadecimal, measure, measure_struct, owned_parts, Array, Owned, Sizes, Type, Way};
use crate::ranges;
use crate::modules::{in_c, plain};
use crate::source::Source;

const HEADER: &str = "\
#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>";

/// For the size of the stack.
const LIMITS: &str = "\
#if defined(__unix__) || defined(__APPLE__)
#include <sys/resource.h>
#endif";

const STRING: &str = "typedef struct { const char *data; size_t size; } anvil_str;";

/// Functions with at least this many bytes of arrays are checked at every call. The rest fits the space kept free.
const LARGE: u64 = 1024;

/// The compiler has to compare every declaration with the header, and refuse a conversion that can lose something.
const FOREIGN: &str = r#"#if !defined(__GNUC__)
#error "calling C needs gcc or clang, which check the declarations"
#endif
#pragma GCC diagnostic push
#pragma GCC diagnostic error "-Wconversion"
#pragma GCC diagnostic error "-Wsign-conversion"
#pragma GCC diagnostic error "-Wint-conversion"
#pragma GCC diagnostic error "-Wimplicit-function-declaration"
#pragma GCC diagnostic error "-Wpointer-sign"
#pragma GCC diagnostic error "-Wincompatible-pointer-types"
#ifdef __clang__
#pragma GCC diagnostic error "-Wincompatible-pointer-types-discards-qualifiers"
#else
#pragma GCC diagnostic error "-Wdiscarded-qualifiers"
#endif
// A declaration without parameters, as in int f(), fits every list of them. No real one fits this list.
struct anvil_none;
#define ANVIL_OPEN(f, ...) __builtin_types_compatible_p(__typeof__(f), __typeof__((f)(__VA_ARGS__))(struct anvil_none *))"#;
/// C turns any number into a bool without a message, but not an address that cannot be null. These functions are
/// never called.
const BOOLS: &str = r#"#ifdef __clang__
#pragma GCC diagnostic ignored "-Weverything"
#pragma GCC diagnostic error "-Wpointer-bool-conversion"
#else
#pragma GCC diagnostic ignored "-Wint-conversion"
#pragma GCC diagnostic error "-Waddress"
#endif"#;
/// The claims that --test-claims can test, in the order of the parameters of anvil_enter.
const TESTED: [Effect; 2] = [Effect::Io, Effect::Alloc];
/// For --test-claims, and for programs that open files. glibc shows the functions of POSIX only if asked.
const POSIX: &str = "\
#ifndef _DEFAULT_SOURCE
#define _DEFAULT_SOURCE
#endif";
const WATCH: &str = r#"#include <errno.h>
#include <sys/stat.h>
#include <unistd.h>
/* A call that is assumed to have no output gets a file instead of the output, and the file has to stay empty.
   During a call that is assumed not to allocate, the number of allocations has to stay the same. */
static int anvil_out, anvil_err, anvil_box, anvil_line, anvil_column;
static const char *anvil_callee;
static bool anvil_no_io, anvil_no_alloc;
static _Atomic int64_t anvil_made;
static int64_t anvil_before;

static void anvil_report(void);

static void anvil_unwatched(void) {
  fputs("anvil: cannot watch the output of C functions\n", stderr);
  _exit(1);
}

static void anvil_watch(void) {
  FILE *box = tmpfile();
  anvil_out = dup(1);
  anvil_err = dup(2);
  if (!box || anvil_out < 0 || anvil_err < 0 || atexit(anvil_report)) anvil_unwatched();
  anvil_box = fileno(box);
}

static inline void anvil_at(int line, int column) {
  anvil_line = line;
  anvil_column = column;
}

static void anvil_enter(const char *callee, bool no_io, bool no_alloc) {
  anvil_callee = callee;
  anvil_no_io = no_io;
  anvil_no_alloc = no_alloc;
  if (no_io) {
    fflush(stdout);
    fflush(stderr);
    if (dup2(anvil_box, 1) < 0 || dup2(anvil_box, 2) < 0) anvil_unwatched();
  }
  anvil_before = anvil_made;
}

static void anvil_broken(const char *did, const char *effect) {
  fflush(stdout);
  fprintf(stderr, "trap: %s %s, but the program assumes no %s at %d:%d\n", anvil_callee, did, effect, anvil_line, anvil_column);
  fflush(NULL);
  _exit(101);
}

static void anvil_leave(void) {
  int error = errno;
  bool allocated = anvil_made != anvil_before;
  if (anvil_no_io) {
    struct stat box;
    fflush(stdout);
    fflush(stderr);
    if (dup2(anvil_out, 1) < 0 || dup2(anvil_err, 2) < 0 || fstat(anvil_box, &box)) anvil_unwatched();
    if (box.st_size) anvil_broken("wrote output", "io");
  }
  if (anvil_no_alloc && allocated) anvil_broken("allocated memory", "alloc");
  anvil_callee = NULL;
  errno = error;
}

static void anvil_held(const char *name, const char *effect, int64_t calls) {
  if (calls) fprintf(stderr, "claims: %s: no %s held in %" PRId64 " call%s\n", name, effect, calls, calls == 1 ? "" : "s");
  else fprintf(stderr, "claims: %s: no %s was not tested, because no call was made\n", name, effect);
}"#;
/// If a function is assumed not to allocate.
const COUNT: &str = r#"/* Counts every allocation of the program, also those that the C library and other libraries make. */
#if defined(__APPLE__)
static const bool anvil_counts = true;
extern void (*malloc_logger)(uint32_t, uintptr_t, uintptr_t, uintptr_t, uintptr_t, uint32_t);

static void anvil_seen(uint32_t type, uintptr_t zone, uintptr_t a, uintptr_t b, uintptr_t result, uint32_t skip) {
  (void)zone, (void)a, (void)b, (void)result, (void)skip;
  if (type & 2) anvil_made++;
}
#elif defined(__GLIBC__)
static const bool anvil_counts = true;
void *__libc_malloc(size_t);
void *__libc_calloc(size_t, size_t);
void *__libc_realloc(void *, size_t);
void *__libc_memalign(size_t, size_t);
void *__libc_valloc(size_t);
void *__libc_pvalloc(size_t);
void __libc_free(void *);
void *memalign(size_t, size_t);
void *valloc(size_t);
void *pvalloc(size_t);
void *malloc(size_t size) { anvil_made++; return __libc_malloc(size); }
void *calloc(size_t count, size_t size) { anvil_made++; return __libc_calloc(count, size); }
void *realloc(void *old, size_t size) { anvil_made++; return __libc_realloc(old, size); }
void *memalign(size_t align, size_t size) { anvil_made++; return __libc_memalign(align, size); }
void *aligned_alloc(size_t align, size_t size) { anvil_made++; return __libc_memalign(align, size); }
void *valloc(size_t size) { anvil_made++; return __libc_valloc(size); }
void *pvalloc(size_t size) { anvil_made++; return __libc_pvalloc(size); }
void free(void *item) { __libc_free(item); }
int posix_memalign(void **item, size_t align, size_t size) {
  if (align < sizeof(void *) || (align & (align - 1))) return EINVAL;
  int error = errno;
  void *made = memalign(align, size);
  errno = error;
  if (!made) return ENOMEM;
  *item = made;
  return 0;
}
#else
static const bool anvil_counts = false;
#endif

static void anvil_count(void) {
#if defined(__APPLE__)
  malloc_logger = anvil_seen;
#endif
  /* One allocation of its own, to see that counting works. */
  void *volatile own = malloc(1);
  free(own);
  if (anvil_counts && !anvil_made) {
    fputs("anvil: cannot count the allocations of C functions\n", stderr);
    _exit(1);
  }
}"#;
const TRAP: &str = r#"static _Noreturn void anvil_trap(const char *reason, int line, int column) {
  fflush(stdout);
  fprintf(stderr, "trap: %s at %d:%d\n", reason, line, column);
  exit(101);
}"#;

const CALL: &str = r#"/* The stack grows down. A quarter of it stays free for calls that are not checked. */
static uintptr_t anvil_stack_end;

static inline uintptr_t anvil_stack(void) {
#if defined(__GNUC__)
  return (uintptr_t)__builtin_frame_address(0);
#else
  char here;
  return (uintptr_t)&here;
#endif
}

static void anvil_start(void) {
#if defined(__unix__) || defined(__APPLE__)
  uintptr_t size = 8 * 1024 * 1024, most = 1024 * 1024 * 1024;
  struct rlimit limit;
  if (getrlimit(RLIMIT_STACK, &limit) == 0 && limit.rlim_cur != RLIM_INFINITY)
    size = limit.rlim_cur < most ? (uintptr_t)limit.rlim_cur : most;
#else
  uintptr_t size = 1024 * 1024;
#endif
  anvil_stack_end = anvil_stack() - size / 4 * 3;
}

/* Before a call. The arrays of the caller and the callee need this many bytes. */
static inline void anvil_call(uint64_t arrays, int line, int column) {
  uintptr_t here = anvil_stack();
  if (here < anvil_stack_end || here - anvil_stack_end < arrays)
    anvil_trap(arrays < 1024 ? "too many nested calls" : "arrays do not fit on the stack", line, column);
}"#;

/// Inlining would move a large array to the caller, which was not checked for it.
const APART: &str = "\
#if defined(__GNUC__)
#define ANVIL_APART __attribute__((noinline))
#else
#define ANVIL_APART
#endif";

const OVERFLOW: &str = r#"static inline int64_t anvil_NAME(int64_t a, int64_t b, int line, int column) {
#if defined(__GNUC__) && !defined(ANVIL_PORTABLE_ARITH)
  int64_t r;
  if (__builtin_NAME_overflow(a, b, &r)) anvil_trap("integer overflow", line, column);
  return r;
#else
  if (CONDITION) anvil_trap("integer overflow", line, column);
  return a SYMBOL b;
#endif
}"#;

// Conditions that hold when the mathematical result does not fit.
const ADD_OVERFLOWS: &str = "(b > 0 && a > INT64_MAX - b) || (b < 0 && a < INT64_MIN - b)";
const SUB_OVERFLOWS: &str = "(b < 0 && a > INT64_MAX + b) || (b > 0 && a < INT64_MIN + b)";
const MUL_OVERFLOWS: &str = "a > 0 ? (b > 0 ? a > INT64_MAX / b : b < INT64_MIN / a)
            : (b > 0 ? a < INT64_MIN / b : a != 0 && b < INT64_MAX / a)";

const DIVIDE: &str = r#"static inline int64_t anvil_NAME(int64_t a, int64_t b, int line, int column) {
  if (b == 0) anvil_trap("division by zero", line, column);
  if (a == INT64_MIN && b == -1) anvil_trap("integer overflow", line, column);
  return a SYMBOL b;
}"#;

const NEG: &str = r#"static inline int64_t anvil_neg(int64_t a, int line, int column) {
  if (a == INT64_MIN) anvil_trap("integer overflow", line, column);
  return -a;
}"#;

const INDEX: &str = r#"static inline size_t anvil_index(int64_t index, int64_t size, int line, int column) {
  if (index < 0 || index >= size) anvil_trap("index out of range", line, column);
  return (size_t)index;
}"#;

const NARROW: &str = r#"static inline uint8_t anvil_narrow(int64_t value, int line, int column) {
  if (value < 0 || value > 255) anvil_trap("number does not fit in u8", line, column);
  return (uint8_t)value;
}"#;

const PRINT_I64: &str = r#"static void anvil_print_i64(int64_t value) {
  if (printf("%" PRId64 "\n", value) < 0) exit(1);
}"#;

const PRINT_BOOL: &str = r#"static void anvil_print_bool(bool value) {
  if (puts(value ? "true" : "false") < 0) exit(1);
}"#;

const TRUNCATE: &str = r#"static inline int64_t anvil_truncate(double value, int line, int column) {
  if (!(value >= -9223372036854775808.0 && value < 9223372036854775808.0)) anvil_trap("number does not fit in i64", line, column);
  return (int64_t)value;
}"#;

const OUTPUT: &str = r#"/* Without this, the C library allocates memory for the first output. On a terminal every line appears at once. */
#if defined(__unix__) || defined(__APPLE__)
#include <unistd.h>
static void anvil_output(void) {
  static char buffer[1 << 16];
  setvbuf(stdout, buffer, isatty(1) ? _IOLBF : _IOFBF, sizeof buffer);
}
#else
static void anvil_output(void) {}
#endif"#;

const PRINT_F64: &str = r#"/* Whole numbers with n parts of 32 bits, the smallest first. */
static void anvil_times(int n, uint32_t *a, uint32_t factor, int count) {
  while (count > 0) {
    uint32_t step = 1;
    for (; count > 0 && step <= UINT32_MAX / factor; count--) step *= factor;
    uint64_t carry = 0;
    for (int i = 0; i < n; i++) {
      carry += (uint64_t)a[i] * step;
      a[i] = (uint32_t)carry;
      carry >>= 32;
    }
  }
}

/* Whether a + b is more than c, less, or the same: 1, -1 or 0. */
static int anvil_order(int n, const uint32_t *a, const uint32_t *b, const uint32_t *c) {
  int64_t left = 0;
  for (int i = n - 1; i >= 0; i--) {
    left = left * 4294967296 + a[i] + b[i] - c[i];
    if (left > 0) return 1;
    if (left < -1) return -1;
  }
  return (int)left;
}

/* The fewest digits that give the same number when read back. The C library could do it, but it allocates memory.
   The number is rest / unit. Whatever is less than half a step away, up or down, is read back as this number. */
static void anvil_print_f64(double value) {
  static const uint32_t zero[36];
  uint32_t rest[36] = {0}, unit[36] = {4}, up[36] = {2}, down[36] = {2};
  union { double value; uint64_t bits; } both = {value};
  uint64_t part = both.bits & 0xfffffffffffff;
  int e = (int)(both.bits >> 52 & 0x7ff), size = 0, count = 0, power;
  char digits[18], text[32];
  if (both.bits >> 63 && value == value) text[size++] = '-';
  if (e == 0x7ff || (e == 0 && part == 0)) {
    if (printf("%.*s%s\n", size, text, e == 0 ? "0.0" : part ? "nan" : "inf") < 0) exit(1);
    return;
  }
  /* The step below a power of two is half as large. */
  if (e > 1 && part == 0) down[0] = 1;
  if (e > 0) part |= (uint64_t)1 << 52;
  else e = 1;
  bool even = part % 2 == 0;
  rest[0] = (uint32_t)(part << 2);
  rest[1] = (uint32_t)(part >> 30);
  e -= 1075;
  /* Enough for every number below, at most 36. */
  int n = (abs(e) + 65) / 32 + 1;
  power = e - 1;
  for (uint64_t left = part; left; left >>= 1) power++;
  /* From the power of two to the power of ten. It can be one too small. */
  power = (power * 78913 - (power < 0 ? 262143 : 0)) / 262144;
  uint32_t *upper[] = {rest, up, down};
  anvil_times(n, unit, 2, -e);
  anvil_times(n, unit, 10, power + 1);
  for (int i = 0; i < 3; i++) {
    anvil_times(n, upper[i], 2, e);
    anvil_times(n, upper[i], 10, -power - 1);
  }
  if (anvil_order(n, rest, zero, unit) >= 0) {
    power++;
    anvil_times(n, unit, 10, 1);
  }
  for (bool done = false; !done;) {
    int digit = 0;
    for (int i = 0; i < 3; i++) anvil_times(n, upper[i], 10, 1);
    for (; anvil_order(n, rest, zero, unit) >= 0; digit++) {
      int64_t left = 0;
      for (int i = 0; i < n; i++) {
        left += (int64_t)rest[i] - unit[i];
        rest[i] = (uint32_t)left;
        left = left < 0 ? -1 : 0;
      }
    }
    int half = anvil_order(n, rest, rest, unit);
    if (half > 0 || (half == 0 && digit % 2)) {
      done = anvil_order(n, rest, up, unit) >= !even;
      digit += done;
    } else {
      done = anvil_order(n, rest, zero, down) < even;
    }
    digits[count++] = (char)('0' + digit);
  }
  if (digits[0] > '9') {
    digits[0] = '1';
    power++;
  }
  bool plain = power >= -5 && power < 16;
  int point = plain ? power : 0;
  for (int i = point < 0 ? point : 0; i < count || i <= point + 1; i++) {
    text[size++] = i >= 0 && i < count ? digits[i] : '0';
    if (i == point) text[size++] = '.';
  }
  if ((plain ? printf("%.*s\n", size, text) : printf("%.*se%c%02d\n", size, text, power < 0 ? '-' : '+', abs(power))) < 0) exit(1);
}"#;

/// The same results on every computer, as in compiler/emit_c.py.
const FLOATS: &str = r#"#include <float.h>
#ifdef __FAST_MATH__
#error "f64 needs a C compiler without -ffast-math"
#endif
#ifdef __clang__
#pragma STDC FP_CONTRACT OFF
#endif
_Static_assert(FLT_EVAL_METHOD == 0 && DBL_MANT_DIG == 53, "f64 needs arithmetic with exactly 64 bits");"#;

/// To find a C bool that gets a double, which both compilers can report.
const FLOAT_BOOLS: &str = r#"#ifdef __clang__
#pragma GCC diagnostic ignored "-Wpointer-bool-conversion"
#pragma GCC diagnostic error "-Wfloat-conversion"
#else
#pragma GCC diagnostic ignored "-Waddress"
#pragma GCC diagnostic error "-Wtraditional-conversion"
#endif"#;

const NEW: &str = r#"/* Room for so many elements, and for one byte if there are none. */
static void *anvil_new(int64_t size, size_t each, int line, int column) {
  if (size < 0) anvil_trap("negative array length", line, column);
  void *item = (uint64_t)size > (uint64_t)PTRDIFF_MAX / each ? NULL : malloc(size ? (size_t)size * each : 1);
  if (!item) anvil_trap("not enough memory", line, column);
  return item;
}"#;

const STOP: &str = r#"static _Noreturn void anvil_stop(uint8_t status) {
  exit(fflush(stdout) != 0 ? 1 : status);
}"#;

/// Instead of stop, in a program for tests.
const STOP_TEST: &str = r#"static _Noreturn void anvil_stop(uint8_t status) {
  fflush(stdout);
  fprintf(stderr, "stop ended the test with status %d\n", status);
  exit(101);
}"#;

/// The exit status of a program for tests if the test passed. 0 can also come from a C function that calls exit.
const PASSED: u8 = 100;

/// Values for tests with parameters. The file has two numbers, how many cases were started and how many there are, and
/// then the values of each case. The first number is changed before each run, so that it names the case that ended the
/// program.
const CASES: &str = r#"#include <string.h>
static FILE *anvil_cases;
static char *anvil_bytes;
static const char *anvil_values;
static uint64_t anvil_started, anvil_all;

static void anvil_take(void *to, size_t size) {
  memcpy(to, anvil_values, size);
  anvil_values += size;
}

static bool anvil_open_cases(const char *path) {
  long size = 0;
  anvil_cases = fopen(path, "r+b");
  if (!anvil_cases || fseek(anvil_cases, 0, SEEK_END) != 0 || (size = ftell(anvil_cases)) < 16) return false;
  anvil_bytes = malloc((size_t)size);
  if (!anvil_bytes || fseek(anvil_cases, 0, SEEK_SET) != 0 || fread(anvil_bytes, 1, (size_t)size, anvil_cases) != (size_t)size) return false;
  anvil_values = anvil_bytes;
  anvil_take(&anvil_started, sizeof anvil_started);
  anvil_take(&anvil_all, sizeof anvil_all);
  return true;
}

static bool anvil_another(void) {
  if (anvil_started == anvil_all) {
    free(anvil_bytes);
    fclose(anvil_cases);
    return false;
  }
  anvil_started++;
  if (fseek(anvil_cases, 0, SEEK_SET) != 0 || fwrite(&anvil_started, sizeof anvil_started, 1, anvil_cases) != 1 || fflush(anvil_cases) != 0) exit(2);
  return true;
}"#;

const TAKE_STR: &str = r#"static anvil_str anvil_take_str(void) {
  int64_t size;
  anvil_str text;
  anvil_take(&size, sizeof size);
  text = (anvil_str){anvil_values, (size_t)size};
  anvil_values += size;
  return text;
}"#;

const TAKE_ROOM: &str = r#"static void *anvil_take_room(int64_t size, size_t each) {
  void *room = malloc(size > 0 ? (size_t)size * each : 1);
  if (!room) exit(2);
  return room;
}"#;

const EXPECT_I64: &str = r#"static _Noreturn void anvil_expect_i64(int64_t left, const char *sign, int64_t right, int line, int column) {
  char reason[64];
  snprintf(reason, sizeof reason, "expected %" PRId64 " %s %" PRId64, left, sign, right);
  anvil_trap(reason, line, column);
}"#;

const EXPECT_F64: &str = r#"#include <string.h>
/* As print shows it. The program ends here, so the C library can do it. */
static const char *anvil_shown(char *text, double value) {
  if (value != value) return "nan";
  if (value - value != 0) return value > 0 ? "inf" : "-inf";
  int digits = 0;
  while (snprintf(text, 32, "%.*e", digits, value), digits < 16 && strtod(text, NULL) != value) digits++;
  char *end = strchr(text, 'e');
  int power = atoi(end + 1);
  if (power >= -5 && power < 16) {
    snprintf(text, 32, "%.*f", digits - power > 1 ? digits - power : 1, value);
  } else if (digits == 0) {
    memmove(end + 2, end, strlen(end) + 1);
    memcpy(end, ".0", 2);
  }
  return text;
}
static _Noreturn void anvil_expect_f64(double left, const char *sign, double right, int line, int column) {
  char reason[96], a[32], b[32];
  snprintf(reason, sizeof reason, "expected %s %s %s", anvil_shown(a, left), sign, anvil_shown(b, right));
  anvil_trap(reason, line, column);
}"#;

const EXPECT_BOOL: &str = r#"static _Noreturn void anvil_expect_bool(bool left, const char *sign, bool right, int line, int column) {
  char reason[32];
  snprintf(reason, sizeof reason, "expected %s %s %s", left ? "true" : "false", sign, right ? "true" : "false");
  anvil_trap(reason, line, column);
}"#;

// If the program reads or writes files.
const SYSTEM: &str = r#"#if !defined(__unix__) && !defined(__APPLE__)
#error "files need a system with the functions of POSIX"
#endif
#include <errno.h>
#include <string.h>
#include <unistd.h>
static _Noreturn void anvil_failed(const char *what, int line, int column) {
  int error = errno;
  fflush(stdout);
  fprintf(stderr, "cannot %s: %s at %d:%d\n", what, strerror(error), line, column);
  exit(1);
}"#;

const OPEN_FILE: &str = r#"#include <fcntl.h>
#include <sys/stat.h>
/* If it fails, the number says why. The first three numbers stay free, because they are the standard files. */
static anvil_stream anvil_open_file(anvil_any_uint8_t path, bool create) {
  char name[4096];
  if (path.size >= 4096 || memchr(path.item, 0, (size_t)path.size)) return (anvil_stream){5, 0};
  memcpy(name, path.item, (size_t)path.size);
  name[path.size] = 0;
  int number;
  do number = open(name, (create ? O_WRONLY | O_CREAT | O_TRUNC : O_RDONLY) | O_CLOEXEC | O_NOCTTY, 0666);
  while (number < 0 && errno == EINTR);
  if (number >= 0 && number < 3) {
    int low = number;
    number = fcntl(low, F_DUPFD_CLOEXEC, 3);
    int error = errno;
    close(low);
    errno = error;
  }
  if (number < 0) {
    switch (errno) {
      case ENOENT: return (anvil_stream){1, 0};
      case ENOTDIR: return (anvil_stream){1, 0};
      case EISDIR: return (anvil_stream){2, 0};
      case EACCES: return (anvil_stream){3, 0};
      case EPERM: return (anvil_stream){3, 0};
      case EROFS: return (anvil_stream){3, 0};
      case EMFILE: return (anvil_stream){4, 0};
      case ENFILE: return (anvil_stream){4, 0};
      case ENAMETOOLONG: return (anvil_stream){5, 0};
      default: return (anvil_stream){6, 0};
    }
  }
  struct stat about;
  if (!create && fstat(number, &about) == 0 && S_ISDIR(about.st_mode)) {
    close(number);
    return (anvil_stream){2, 0};
  }
  return (anvil_stream){number, create ? 2 : 1};
}"#;

const CLOSE_FILE: &str = r#"/* Standard input, output and errors stay open. Some systems report only now that writing failed. */
static void anvil_close_file(const anvil_stream *file) {
  if (file->open == 0 || file->number < 3) return;
  if (close(file->number) == 0 || file->open == 1 || errno == EINTR) return;
  int error = errno;
  fflush(stdout);
  fprintf(stderr, "cannot write: %s\n", strerror(error));
  exit(1);
}"#;

const PROBLEM: &str = r#"static anvil_str anvil_problem(const anvil_stream *file) {
  static const char *const problems[] = {"", "does not exist", "is a folder", "not allowed", "too many open files", "is not a possible name", "cannot be opened"};
  const char *text = problems[file->open ? 0 : file->number];
  return (anvil_str){text, strlen(text)};
}"#;

const READ_FILE: &str = r#"/* Gives 0 only at the end of the file, because there is always room for a byte. */
static int64_t anvil_read_file(const anvil_stream *file, anvil_any_uint8_t bytes, int64_t from, int line, int column) {
  if (from < 0 || from >= bytes.size) anvil_trap("index out of range", line, column);
  if (file->open != 1) anvil_trap(file->open ? "file is not open for reading" : "file is not open", line, column);
  int64_t room = bytes.size - from;
  ssize_t count;
  do count = read(file->number, bytes.item + from, (size_t)(room < 1073741824 ? room : 1073741824));
  while (count < 0 && errno == EINTR);
  if (count < 0) anvil_failed("read", line, column);
  return count;
}"#;

const WRITE_FILE: &str = r#"/* What was printed before comes first. */
static void anvil_write_file(const anvil_stream *file, anvil_any_uint8_t bytes, int64_t from, int64_t to, int line, int column) {
  if (from < 0 || to < from || to > bytes.size) anvil_trap("index out of range", line, column);
  if (file->open != 2) anvil_trap(file->open ? "file is not open for writing" : "file is not open", line, column);
  if (file->number == 1 && fflush(stdout) != 0) anvil_failed("write", line, column);
  while (from < to) {
    int64_t left = to - from;
    ssize_t count = write(file->number, bytes.item + from, (size_t)(left < 1073741824 ? left : 1073741824));
    if (count < 0 && errno == EINTR) continue;
    if (count < 0) anvil_failed("write", line, column);
    from += count;
  }
}"#;

// What standard input, output and error are open for, by number: 1 to read, 2 to write.
const OPEN: [u8; 3] = [1, 2, 2];

// If main takes the arguments of the program.
const ARGUMENTS: &str = r#"/* The size of a text, if it is UTF-8. */
static bool anvil_text(const char *text, size_t *size) {
  const unsigned char *at = (const unsigned char *)text;
  while (*at) {
    unsigned char first = *at++;
    int more = first < 0x80 ? 0 : first >= 0xc2 && first < 0xe0 ? 1 : first >= 0xe0 && first < 0xf0 ? 2 : first >= 0xf0 && first < 0xf5 ? 3 : -1;
    unsigned char least = first == 0xe0 ? 0xa0 : first == 0xf0 ? 0x90 : 0x80, most = first == 0xed ? 0x9f : first == 0xf4 ? 0x8f : 0xbf;
    if (more < 0) return false;
    for (; more > 0; more--, at++) {
      if (*at < least || *at > most) return false;
      least = 0x80;
      most = 0xbf;
    }
  }
  *size = (size_t)(at - (const unsigned char *)text);
  return true;
}

/* What comes after the name of the program. The memory stays until the program ends. */
static anvil_str *anvil_arguments(int count, char **words) {
  anvil_str *item = malloc((size_t)(count > 1 ? count : 1) * sizeof *item);
  if (!item) {
    fputs("not enough memory for the arguments\n", stderr);
    exit(1);
  }
  for (int i = 1; i < count; i++) {
    item[i - 1].data = words[i];
    if (!anvil_text(words[i], &item[i - 1].size)) {
      fprintf(stderr, "argument %d is not valid UTF-8\n", i);
      exit(1);
    }
  }
  return item;
}"#;

const PRINT_STR: &str = r"static void anvil_print_str(anvil_str value) {
  if (fwrite(value.data, 1, value.size, stdout) != value.size || putchar('\n') < 0) exit(1);
}";

/// A function in the C runtime. Only those a program needs are emitted, in
/// the order of `HELPERS`.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Helper {
    Binary(BinaryOp),
    Neg,
    Index,
    Narrow,
    Truncate,
    New,
    /// Of a value of this type.
    Print(&'static str),
    OpenFile,
    CloseFile,
    Problem,
    ReadFile,
    WriteFile,
    /// If a value of this type is not as expected. Without a type, there is no function.
    Expect(Option<&'static str>),
    Stop,
}

const HELPERS: [Helper; 23] = [
    Helper::Binary(BinaryOp::Add),
    Helper::Binary(BinaryOp::Sub),
    Helper::Binary(BinaryOp::Mul),
    Helper::Binary(BinaryOp::Div),
    Helper::Binary(BinaryOp::Rem),
    Helper::Neg,
    Helper::Index,
    Helper::Narrow,
    Helper::Truncate,
    Helper::New,
    Helper::Print("i64"),
    Helper::Print("f64"),
    Helper::Print("bool"),
    Helper::Print("str"),
    Helper::OpenFile,
    Helper::CloseFile,
    Helper::Problem,
    Helper::ReadFile,
    Helper::WriteFile,
    Helper::Expect(Some("i64")),
    Helper::Expect(Some("f64")),
    Helper::Expect(Some("bool")),
    Helper::Stop,
];

impl Helper {
    fn needed_by(op: &Op, types: &Types) -> Option<Helper> {
        match op {
            Op::Binary(op, ..) if op.is_arithmetic() => Some(Helper::Binary(*op)),
            Op::Neg(_) => Some(Helper::Neg),
            Op::Index(..) => Some(Helper::Index),
            Op::Narrow(_) => Some(Helper::Narrow),
            Op::Truncate(_) => Some(Helper::Truncate),
            Op::New(..) | Op::Clone(_) => Some(Helper::New),
            Op::Stop(_) => Some(Helper::Stop),
            Op::Expect(_, compared) => Some(Helper::Expect(compared.map(|(_, left, _)| printed(&types.of[&left])))),
            Op::OpenFile(..) => Some(Helper::OpenFile),
            Op::Problem(_) => Some(Helper::Problem),
            Op::ReadFile(..) => Some(Helper::ReadFile),
            Op::WriteFile(..) => Some(Helper::WriteFile),
            Op::Print(value) => Some(Helper::Print(printed(&types.of[value]))),
            _ => None,
        }
    }

    fn can_trap(self) -> bool {
        !matches!(self, Helper::Print(_) | Helper::Problem | Helper::Stop)
    }

    fn code(self) -> String {
        match self {
            Helper::Binary(op) => {
                let template = match op {
                    BinaryOp::Add => OVERFLOW.replace("CONDITION", ADD_OVERFLOWS),
                    BinaryOp::Sub => OVERFLOW.replace("CONDITION", SUB_OVERFLOWS),
                    BinaryOp::Mul => OVERFLOW.replace("CONDITION", MUL_OVERFLOWS),
                    _ => DIVIDE.into(),
                };
                template.replace("NAME", op.name()).replace("SYMBOL", op.symbol())
            }
            Helper::Neg => NEG.into(),
            Helper::Index => INDEX.into(),
            Helper::Narrow => NARROW.into(),
            Helper::Truncate => TRUNCATE.into(),
            Helper::New => NEW.into(),
            Helper::Print("f64") => PRINT_F64.into(),
            Helper::Print("i64") => PRINT_I64.into(),
            Helper::Print("bool") => PRINT_BOOL.into(),
            Helper::Print(_) => PRINT_STR.into(),
            Helper::OpenFile => OPEN_FILE.into(),
            Helper::CloseFile => CLOSE_FILE.into(),
            Helper::Problem => PROBLEM.into(),
            Helper::ReadFile => READ_FILE.into(),
            Helper::WriteFile => WRITE_FILE.into(),
            Helper::Expect(Some("i64")) => EXPECT_I64.into(),
            Helper::Expect(Some("f64")) => EXPECT_F64.into(),
            Helper::Expect(_) => EXPECT_BOOL.into(),
            Helper::Stop => STOP.into(),
        }
    }
}

/// The registers of one function.
struct Types {
    /// In the order they are assigned in the text, for declarations.
    ordered: Vec<(Register, Type)>,
    of: HashMap<Register, Type>,
    /// The results of instructions whose check never fails.
    unneeded: HashSet<Register>,
}

impl Types {
    fn new(function: &Function, keep_checks: bool) -> Self {
        let items = function.blocks.iter().flat_map(|block| &block.instructions);
        let ordered: Vec<_> = items.filter_map(|item| item.result.clone()).collect();
        let unneeded = if keep_checks { HashSet::new() } else { ranges::unneeded(function) };
        Types { of: ordered.iter().cloned().collect(), ordered, unneeded }
    }

    fn needs_check(&self, item: &Instruction) -> bool {
        item.result.as_ref().map_or(true, |(register, _)| !self.unneeded.contains(register))
    }
}

/// Whether the program calls sqrt. Linux has it in a library of its own, m.
pub fn needs_math(module: &Module) -> bool {
    let mut instructions = module.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions);
    instructions.any(|item| matches!(item.op, Op::SquareRoot(_)))
}

/// The module must have passed validation. The source gives traps their line and column.
/// With `test_claims`, the program stops when a C function writes output or allocates memory although it is assumed not to.
/// With `keep_checks`, it also has the checks that can never fail.
/// With the names of tests, the program runs the one whose number it is given, instead of main.
pub fn emit(module: &Module, source: &Source, test_claims: bool, keep_checks: bool, tests: &[String]) -> String {
    let watched = module.externs.iter().filter(|e| test_claims && TESTED.iter().any(|effect| e.assumes.contains(effect)));
    let watched: HashSet<_> = watched.map(|e| &*e.name).collect();
    let counts = test_claims && module.externs.iter().any(|e| e.assumes.contains(&Effect::Alloc));
    let functions: Vec<_> = module.functions.iter().map(|f| (f, Types::new(f, keep_checks))).collect();
    let mut needed: HashSet<_> = functions
        .iter()
        .flat_map(|(f, types)| {
            let items = f.blocks.iter().flat_map(|block| &block.instructions);
            items.filter(|item| types.needs_check(item)).filter_map(|item| Helper::needed_by(&item.op, types))
        })
        .collect();
    let opens = needed.contains(&Helper::OpenFile);
    if opens {
        needed.insert(Helper::CloseFile);
    }
    // Functions that call others. A leaf uses the space that stays free, so calls to it are not checked.
    // A leaf with large arrays is checked.
    let structs: Structs = module.structs.iter().map(|s| (&*s.name, &*s.fields)).collect();
    let sizes = sizes(module, &structs);
    let arrays: HashMap<_, _> = module.functions.iter().map(|f| (&*f.name, array_bytes(f, &sizes))).collect();
    let is_deep = |f: &&Function| calls(f).next().is_some() || arrays[&*f.name] >= LARGE;
    let deep: HashSet<_> = module.functions.iter().filter(is_deep).map(|f| &*f.name).collect();
    let frames = Frames { arrays, deep, structs, owned: ir::owned(&module.structs), watched, opens };
    let start_at = |f: &&Function| if tests.is_empty() { f.name == "main" } else { tests.contains(&f.name) };
    let large_start = module.functions.iter().filter(start_at).any(|f| frames.arrays[&*f.name] >= LARGE);
    let checked = large_start || module.functions.iter().flat_map(calls).any(|name| frames.deep.contains(name));
    let is_watched = !frames.watched.is_empty();
    let mut parts = Vec::new();
    if is_watched || opens {
        parts.push(POSIX.to_string());
    }
    parts.push(HEADER.into());
    if checked {
        parts.push(LIMITS.into());
    }
    let prints = needed.iter().any(|helper| matches!(helper, Helper::Print(_)));
    if prints {
        parts.push(OUTPUT.into());
    }
    parts.push(STRING.into());
    if is_watched {
        parts.extend(files(source));
        parts.push(named(WATCH, source));
    }
    if counts {
        parts.push(COUNT.into());
    }
    if functions.iter().any(|(_, types)| types.ordered.iter().any(|(_, ty)| *ty == Type::F64)) {
        parts.push(FLOATS.into());
    }
    if needs_math(module) {
        parts.push("#include <math.h>".into());
    }
    let definitions = definitions(module, &frames.structs);
    if !definitions.is_empty() {
        parts.push(definitions.join("\n"));
    }
    if !module.externs.is_empty() {
        parts.push(foreign(&module.externs, source, &frames.watched));
    }
    if is_watched {
        parts.push(report(&module.externs));
    }
    if checked || needed.iter().any(|helper| helper.can_trap()) {
        if !is_watched {
            parts.extend(files(source));
        }
        parts.push(named(TRAP, source));
    }
    if frames.opens || needed.contains(&Helper::ReadFile) || needed.contains(&Helper::WriteFile) {
        parts.push(named(SYSTEM, source));
    }
    if checked {
        parts.push(CALL.into());
    }
    if frames.arrays.values().any(|size| *size >= LARGE) {
        parts.push(APART.into());
    }
    parts.extend(HELPERS.iter().filter(|helper| needed.contains(helper)).map(|helper| match helper {
        Helper::Stop if !tests.is_empty() => STOP_TEST.into(),
        helper => helper.code(),
    }));
    let declarations: Vec<_> = module.functions.iter().map(|f| signature(f, &frames) + ";").collect();
    parts.push(declarations.join("\n"));
    parts.extend(functions.iter().map(|(f, types)| function(f, types, source, &frames)));
    let mut start = String::from(if prints { "  anvil_output();\n" } else { "" });
    if is_watched {
        start += "  anvil_watch();\n";
    }
    if counts {
        start += "  anvil_count();\n";
    }
    if checked {
        start += "  anvil_start();\n";
    }
    // The stack for the arrays of the first function, if they are large.
    let room = |f: &Function| match frames.arrays[&*f.name] {
        size if size >= LARGE => {
            let (line, column) = source.flat(f.span.start);
            format!("  anvil_call({size}, {line}, {column});\n")
        }
        _ => String::new(),
    };
    if !tests.is_empty() {
        let find = |name: &String| module.functions.iter().find(|f| f.name == *name).expect("tests are kept");
        let ordered: Vec<_> = tests.iter().map(find).collect();
        let chosen: Vec<_> = ordered.iter().flat_map(|f| &f.slots[..f.params]).map(|slot| &slot.ty).collect();
        if !chosen.is_empty() {
            parts.extend(taken(&chosen, &frames.structs));
        }
        let mut cases = String::new();
        for (n, f) in ordered.into_iter().enumerate() {
            let runs = if f.params > 0 { cases_of(f, &frames) } else { format!("  mend_{}();\n", in_c(&f.name)) };
            write!(cases, "  case {n}:\n{}{runs}  break;\n", room(f)).expect("writing to a string");
        }
        parts.push(format!(
            "int main(int count, char **words) {{\n{start}  switch (count > 1 ? atoi(words[1]) : -1) {{\n{cases}  \
             default:\n  return 2;\n  }}\n  return fflush(stdout) != 0 ? 1 : {PASSED};\n}}"
        ));
        return parts.join("\n\n") + "\n";
    }
    let main = module.functions.iter().find(|f| f.name == "main").expect("validated");
    start += &room(main);
    let (mut given, mut arguments) = ("void", String::new());
    if main.params > 0 {
        parts.push(ARGUMENTS.into());
        given = "int count, char **words";
        let kind = c_type(&main.slots[0].ty);
        arguments = format!("({kind}){{anvil_arguments(count, words), count > 1 ? count - 1 : 0}}");
    }
    parts.push(format!("int main({given}) {{\n{start}  mend_main({arguments});\n  return fflush(stdout) != 0;\n}}"));
    parts.join("\n\n") + "\n"
}

/// Text for the inside of a C string. Letters, digits and the usual characters of paths stay readable.
fn readable(text: &str) -> String {
    let escaped = |byte: u8| match byte {
        b'_' | b'-' | b'.' | b'/' => char::from(byte).into(),
        _ if byte.is_ascii_alphanumeric() => char::from(byte).into(),
        _ => format!("\\{byte:03o}"),
    };
    text.bytes().map(escaped).collect()
}

/// Code that prints a position. With several files, it also prints the name of the file.
fn named(code: &str, source: &Source) -> String {
    let mut code = code.to_string();
    if source.files().len() > 1 {
        code = code.replace("at %d:%d\\n", "at %s%d:%d\\n");
        for (line, column) in [("anvil_line", "anvil_column"), ("line", "column")] {
            code = code.replace(
                &format!(", {line}, {column});\n  "),
                &format!(", anvil_file({line})->name, {line} - anvil_file({line})->before, {column});\n  "),
            );
        }
    }
    code
}

/// The names of the files, if there are several.
fn files(source: &Source) -> Option<String> {
    let row = |(name, start, before): (&str, usize, usize)| {
        let name = if start > 0 { readable(name) + ":" } else { String::new() };
        format!("  {{{before}, \"{name}\"}},")
    };
    let rows: Vec<_> = source.files().map(row).collect();
    let last = rows.len().checked_sub(1).filter(|last| *last > 0)?;
    Some(format!(
        "\
/* Line numbers count through all files of the program. */
typedef struct {{ int before; const char *name; }} anvil_place;
static const anvil_place anvil_files[] = {{
{}
}};

static const anvil_place *anvil_file(int line) {{
  const anvil_place *file = anvil_files + {last};
  while (file->before >= line) file--;
  return file;
}}",
        rows.join("\n")
    ))
}

/// The arguments of calls that look for a C bool. The name appears in the error.
const GIVEN: [(&str, &str); 7] = [
    ("int64_t", "i64_given_to_a_C_bool"),
    ("uint8_t", "u8_given_to_a_C_bool"),
    ("double", "f64_given_to_a_C_bool"),
    ("int64_t", "array_given_to_a_C_bool"),
    ("uint8_t", "bytes_given_to_a_C_bool"),
    ("double", "fractions_given_to_a_C_bool"),
    ("bool", "bool_given"),
];

/// The variable in `GIVEN` for a parameter of this type.
fn given(ty: &Type) -> &'static str {
    match ty.target().and_then(Type::element) {
        Some(Type::U8) => "bytes_given_to_a_C_bool",
        Some(Type::F64) => "fractions_given_to_a_C_bool",
        Some(_) => "array_given_to_a_C_bool",
        None => match ty {
            Type::U8 => "u8_given_to_a_C_bool",
            Type::F64 => "f64_given_to_a_C_bool",
            Type::Bool => "bool_given",
            _ => "i64_given_to_a_C_bool",
        },
    }
}

/// A function around each C function. Only these use the header.
fn foreign(externs: &[Extern], source: &Source, watched: &HashSet<&str>) -> String {
    let mut seen = HashSet::new();
    let headers = externs.iter().map(|e| &e.header).filter(|header| seen.insert(*header));
    let mut out: Vec<_> = headers.map(|header| format!("#include \"{header}\"")).collect();
    out.push(FOREIGN.into());
    let (mut probes, mut floats) = (Vec::new(), Vec::new());
    for Extern { name, params, lends, result, assumes, span, .. } in externs {
        let is_watched = watched.contains(&**name);
        let (own, name) = (in_c(name), plain(name));
        // Errors of the C compiler name the line of the declaration.
        let file = source.other_file(span.start).map_or("Mend source".into(), readable);
        let line = format!("#line {} \"{file}\"", source.position(span.start).0);
        if params.iter().any(|ty| *ty != Type::Bool) {
            // A number for a double has no address that fits.
            let address = |ty: &Type| if *ty == Type::F64 { given(ty).into() } else { format!("&{}", given(ty)) };
            let names = GIVEN.iter().filter(|(_, name)| params.iter().any(|ty| given(ty) == *name));
            let values: String = names.map(|(ty, name)| format!("{ty} {name} = 0; ")).collect();
            let plain = |ty: &Type| if *ty == Type::Bool { "true".into() } else { address(ty) };
            let args = params.iter().map(plain).collect::<Vec<_>>().join(", ");
            probes.push(line.clone());
            probes.push(format!("static inline void anvil_i64_{own}(void) {{ {values}(void)({name})({args}); }}"));
            if params.contains(&Type::F64) {
                let args = params.iter().map(address).collect::<Vec<_>>().join(", ");
                floats.push(line.clone());
                floats.push(format!("static inline void anvil_f64_{own}(void) {{ {values}(void)({name})({args}); }}"));
            }
        }
        // An array of any length arrives as the address of its first element.
        let plain = |ty: &Type| match ty.target().and_then(Type::any_length) {
            Some(element) => element.clone().reference(),
            None => ty.clone(),
        };
        let params: Vec<_> = params.iter().map(plain).collect();
        let is_list = |ty: &Type| ty.target().is_some();
        let item = |ty: &Type| if ty.target().and_then(Type::array).is_some() { "->item" } else { "" };
        let args = params.iter().enumerate().map(|(n, ty)| format!("a{n}{}", item(ty)));
        let args: Vec<_> = args.collect();
        let params = params.iter().zip(lends).enumerate().map(|(n, (ty, lent))| {
            format!("{}{}", if is_list(ty) && !lent { "const " } else { "" }, declare(ty, &format!("a{n}")))
        });
        let params: Vec<_> = params.collect();
        let params = if params.is_empty() { "void".into() } else { params.join(", ") };
        let (kind, before) = if *result == Type::Unit { ("void".into(), "(void)") } else { (c_type(result), "return ") };
        let args = args.join(", ");
        let mut checks = format!(
            "_Static_assert(!ANVIL_OPEN({name}, {args}), \"{name} is declared without its parameters. \
             If it has none, the header has to say {name}(void)\"); "
        );
        if *result == Type::Bool {
            checks += &format!(
                "_Static_assert(__builtin_types_compatible_p(__typeof__(({name})({args})), _Bool), \
                 \"{name} does not give a C bool. Declare an i64 and compare it\"); "
            );
        }
        let mut call = format!("{before}({name})({args});");
        if is_watched {
            let (kept, back) = match result {
                Type::Unit => ("(void)".into(), ""),
                _ => (format!("{kind} result = "), " return result;"),
            };
            let claims = TESTED.map(|effect| assumes.contains(&effect).to_string()).join(", ");
            call = format!(
                "anvil_calls_{own}++; anvil_enter(\"{name}\", {claims}); {kept}({name})({args}); anvil_leave();{back}"
            );
            out.push(format!("static int64_t anvil_calls_{own};"));
        }
        out.push(line);
        out.push(format!("static inline {kind} anvil_c_{own}({params}) {{ {checks}{call} }}"));
    }
    if !probes.is_empty() {
        out.push(BOOLS.into());
        out.append(&mut probes);
    }
    if !floats.is_empty() {
        out.push(FLOAT_BOOLS.into());
        out.append(&mut floats);
    }
    out.push("#line 1 \"generated C\"".into());
    out.push("#pragma GCC diagnostic pop".into());
    out.join("\n")
}

/// Write to standard error which claims were tested. Also runs if a C function ends the program.
fn report(externs: &[Extern]) -> String {
    let mut out = String::from("static void anvil_report(void) {\n  if (anvil_callee) anvil_leave();\n  fflush(stdout);\n");
    for (Extern { name, .. }, effect) in externs.iter().flat_map(|e| e.assumes.iter().map(move |effect| (e, *effect))) {
        let (own, name) = (in_c(name), plain(name));
        let held = format!("anvil_held(\"{name}\", \"{}\", anvil_calls_{own});", effect.name());
        let untested = |why| format!("fputs(\"claims: {name}: no {} cannot be tested{why}\\n\", stderr);", effect.name());
        let line = match effect {
            Effect::Io => held,
            Effect::Alloc => format!("if (anvil_counts) {held} else {}", untested(" on this system")),
            _ => untested(""),
        };
        out += &format!("  {line}\n");
    }
    out + "}"
}

/// The names a function calls.
fn calls(f: &Function) -> impl Iterator<Item = &str> {
    f.blocks.iter().flat_map(|block| &block.instructions).filter_map(|item| match &item.op {
        Op::Call(name, _) => Some(&**name),
        _ => None,
    })
}

/// What is known about the stack each function needs.
struct Frames<'a> {
    /// Whether the program opens files, so that they have to be closed.
    opens: bool,
    /// The bytes of its arrays. Those it is given are in its caller.
    arrays: HashMap<&'a str, u64>,
    /// The functions that are checked before a call.
    deep: HashSet<&'a str>,
    structs: Structs<'a>,
    owned: Owned,
    /// The C functions whose output is watched.
    watched: HashSet<&'a str>,
}

/// The fields of each structure.
type Structs<'a> = HashMap<&'a str, &'a [Slot]>;

/// The C types for all arrays and structures that the functions hold, each after those inside it.
fn definitions(module: &Module, structs: &Structs) -> Vec<String> {
    fn define(ty: &Type, structs: &Structs, seen: &mut HashSet<Type>, out: &mut Vec<String>) {
        if !ty.is_composite() || seen.contains(ty) {
            return;
        }
        let body = match ty {
            Type::Array(array) => {
                define(&array.element, structs, seen, out);
                format!("{}[{}];", declare(&array.element, "item"), array.length)
            }
            Type::Any(element) => {
                define(element, structs, seen, out);
                declare(&(**element).clone().reference(), "item") + "; int64_t size;"
            }
            Type::Struct(name) => {
                let fields = structs[&**name];
                fields.iter().for_each(|field| define(&field.ty, structs, seen, out));
                let fields: Vec<_> = fields.iter().map(|f| declare(&f.ty, &format!("mend_{}", f.name)) + ";").collect();
                fields.join(" ")
            }
            Type::File => "int number, open;".into(),
            _ => unreachable!("only these have parts"),
        };
        out.push(format!("typedef struct {{ {body} }} {};", c_type(ty)));
        seen.insert(ty.clone());
    }
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for f in &module.functions {
        for ty in f.slots.iter().map(|slot| &slot.ty).chain([&f.result]) {
            define(ty, structs, &mut seen, &mut out);
        }
    }
    for ty in module.externs.iter().flat_map(|e| &e.params) {
        if let Type::Ref(ty) = ty {
            define(ty, structs, &mut seen, &mut out);
        }
    }
    let mut items = module.functions.iter().flat_map(|f| &f.blocks).flat_map(|block| &block.instructions);
    if items.any(|item| matches!(item.op, Op::Bytes(_) | Op::OpenFile(..) | Op::ReadFile(..) | Op::WriteFile(..))) {
        define(&Type::Any(Type::U8.into()), structs, &mut seen, &mut out);
    }
    out
}

/// The measure of each structure, after those inside it.
fn sizes(module: &Module, structs: &Structs) -> Sizes {
    let mut sizes = Sizes::new();
    let mut stack: Vec<&str> = Vec::new();
    for root in &module.structs {
        stack.push(&root.name);
        while let Some(&name) = stack.last() {
            let before = stack.len();
            stack.extend(structs[name].iter().filter_map(|field| match field.ty.innermost() {
                Type::Struct(inner) if !sizes.contains_key(inner) => Some(&**inner),
                _ => None,
            }));
            if stack.len() == before {
                let measure = measure_struct(structs[name].iter().map(|field| &field.ty), &sizes);
                sizes.insert(name.into(), measure);
                stack.pop();
            }
        }
    }
    sizes
}

/// Free all that a value owns. It is an array of any length, or the address of a structure or a file.
///
/// If the program opens no files, there are only the standard ones, and they stay open when their owner ends.
fn free(value: &str, ty: &Type, frames: &Frames) -> String {
    if ty.any_length().is_some() {
        return format!("free({value}.item)");
    }
    let call = |way: &Way| {
        let (part, inner) = owner(way, ty, &frames.structs);
        match inner {
            Type::File if !frames.opens => None,
            Type::File if part.is_empty() => Some(format!("anvil_close_file({value})")),
            Type::File => Some(format!("anvil_close_file(&{value}->{part})")),
            _ => Some(format!("free({value}->{part}.item)")),
        }
    };
    owned_parts(ty, &frames.owned).iter().filter_map(call).collect::<Vec<_>>().join(";\n  ")
}

/// An array or a file that a value owns, given the way to it: the name of its place in C and its type.
fn owner<'a>(way: &[usize], ty: &'a Type, structs: &Structs<'a>) -> (String, &'a Type) {
    let (mut names, mut inner) = (Vec::new(), ty);
    for number in way {
        let Type::Struct(name) = inner else { unreachable!("only a structure has a field") };
        let field = &structs[&**name][*number];
        names.push(format!("mend_{}", field.name));
        inner = &field.ty;
    }
    (names.join("."), inner)
}

/// Functions that read a value of each type with parts, those for its parts first.
fn taken(params: &[&Type], structs: &Structs) -> Vec<String> {
    #[derive(Default)]
    struct Found {
        seen: HashSet<Type>,
        code: Vec<String>,
        strings: bool,
    }
    fn take(ty: &Type, place: &str, structs: &Structs, found: &mut Found) -> String {
        if *ty == Type::Str {
            found.strings = true;
            return format!("{place} = anvil_take_str();");
        }
        if !ty.is_composite() {
            return format!("anvil_take(&{place}, sizeof {place});");
        }
        let kind = c_type(ty);
        if !found.seen.contains(ty) {
            let body = match ty {
                Type::Array(array) => {
                    let part = take(&array.element, "to->item[n]", structs, found);
                    format!("  for (size_t n = 0; n < {}; n++) {part}\n", array.length)
                }
                Type::Any(element) => {
                    let part = take(element, "item[n]", structs, found);
                    let item = declare(&(**element).clone().reference(), "item");
                    format!(
                        "  {item};\n  anvil_take(&to->size, sizeof to->size);\n  item = anvil_take_room(to->size, sizeof *item);\n  \
                         for (int64_t n = 0; n < to->size; n++) {part}\n  to->item = item;\n"
                    )
                }
                Type::Struct(name) => {
                    let mut part = |field: &Slot| take(&field.ty, &format!("to->mend_{}", field.name), structs, found);
                    structs[&**name].iter().map(|field| format!("  {}\n", part(field))).collect()
                }
                _ => unreachable!("no value can be chosen for a file"),
            };
            found.code.push(format!("static void anvil_take_{kind}({kind} *to) {{\n{body}}}"));
            found.seen.insert(ty.clone());
        }
        format!("anvil_take_{kind}(&{place});")
    }
    let mut found = Found::default();
    for ty in params {
        take(ty, "", structs, &mut found);
    }
    let mut parts = vec![CASES.to_string()];
    if found.strings {
        parts.push(TAKE_STR.into());
    }
    if found.seen.iter().any(|ty| ty.any_length().is_some()) {
        parts.push(TAKE_ROOM.into());
    }
    parts.extend(found.code);
    parts
}

/// Run a test with parameters once for each case in the file.
fn cases_of(f: &Function, frames: &Frames) -> String {
    let params = || f.slots[..f.params].iter().map(|slot| &slot.ty).enumerate();
    let mut lines: Vec<String> = Vec::new();
    // Large values would not fit on the stack.
    lines.extend(params().map(|(n, ty)| format!("static {};", declare(ty, &format!("v{n}")))));
    lines.extend(params().map(|(n, ty)| match ty {
        Type::Str => format!("v{n} = anvil_take_str();"),
        _ if ty.is_composite() => format!("anvil_take_{}(&v{n});", c_type(ty)),
        _ => format!("anvil_take(&v{n}, sizeof v{n});"),
    }));
    let given: Vec<_> = params().map(|(n, ty)| format!("{}v{n}", if ty.in_place() { "&" } else { "" })).collect();
    lines.push(format!("mend_{}({});", in_c(&f.name), given.join(", ")));
    for (n, ty) in params() {
        let end = free(&if ty.in_place() { format!("(&v{n})") } else { format!("v{n}") }, ty, frames);
        if !end.is_empty() {
            lines.push(end + ";");
        }
    }
    let body: String = lines.iter().map(|line| format!("    {line}\n")).collect();
    format!("  if (count < 3 || !anvil_open_cases(words[2])) return 2;\n  while (anvil_another()) {{\n{body}  }}\n")
}

fn array_bytes(f: &Function, sizes: &Sizes) -> u64 {
    let values = f.slots[f.params..].iter().filter(|slot| slot.ty.in_place());
    values.map(|slot| measure(&slot.ty, sizes).size.next_multiple_of(16)).sum()
}

/// The C type of a value, or of a reference to one.
fn c_type(ty: &Type) -> String {
    match ty {
        Type::I64 => "int64_t".into(),
        Type::F64 => "double".into(),
        Type::U8 => "uint8_t".into(),
        Type::Bool => "bool".into(),
        Type::Str => "anvil_str".into(),
        Type::Unit => "void".into(),
        Type::Enum(_) => unreachable!("the IR has bytes instead"),
        Type::Struct(name) => format!("mend_{}", in_c(name)),
        Type::File => "anvil_stream".into(),
        Type::Ref(ty) if ty.any_length().is_some() => c_type(ty),
        Type::Ref(ty) => c_type(ty) + " *",
        Type::Any(element) => {
            // An address and a length. Other names have a number in this place.
            let name = c_type(element);
            format!("anvil_any_{}", name.strip_prefix("anvil_").unwrap_or(&name))
        }
        Type::Array(_) => {
            // Every length comes before the name of the innermost type, so two types never share a name. A structure
            // and a function cannot either.
            let (mut out, mut inner) = (String::from("anvil_"), ty);
            while let Some(array) = inner.array() {
                write!(out, "{}_", array.length).expect("writing to a string");
                inner = &array.element;
            }
            match inner {
                Type::Struct(name) => out + "mend_" + &in_c(name),
                _ => out + &inner.to_string(),
            }
        }
    }
}

/// A declaration without its semicolon.
fn declare(ty: &Type, name: &str) -> String {
    let kind = c_type(ty);
    if kind.ends_with('*') { kind + name } else { format!("{kind} {name}") }
}

fn signature(f: &Function, frames: &Frames) -> String {
    let mut params: Vec<_> = f.slots[..f.params]
        .iter()
        .enumerate()
        .map(|(n, slot)| declare(&slot.ty.passed(), &format!("s{n}")))
        .collect();
    let mut result = &f.result;
    if result.in_place() {
        params.push(declare(&result.passed(), "result"));
        result = &Type::Unit;
    }
    let params = if params.is_empty() { "void".into() } else { params.join(", ") };
    let apart = if frames.arrays[&*f.name] >= LARGE { "ANVIL_APART " } else { "" };
    format!("static {apart}{} mend_{}({params})", c_type(result), in_c(&f.name))
}

fn function(f: &Function, types: &Types, source: &Source, frames: &Frames) -> String {
    let mut out = signature(f, frames) + " {";
    let mut line = |text: String| {
        out.push('\n');
        out.push_str(&text);
    };
    for (n, slot) in f.slots.iter().enumerate().skip(f.params) {
        let zero = match slot.ty {
            Type::Bool => " = false",
            Type::Str | Type::Any(_) => " = {0, 0}",
            Type::Array(_) | Type::Struct(_) | Type::File => "",
            _ => " = 0",
        };
        line(format!("  {}{zero};", declare(&slot.ty, &format!("s{n}"))));
    }
    for (register, ty) in &types.ordered {
        line(format!("  {};", declare(ty, &format!("r{register}"))));
    }
    for (n, block) in f.blocks.iter().enumerate() {
        if n > 0 {
            line(format!("b{n}:;"));
        }
        for item in &block.instructions {
            match &item.op {
                Op::Call(name, _) if frames.deep.contains(&**name) => {
                    let (row, column) = source.flat(item.span.start);
                    let size = frames.arrays[&*f.name] + frames.arrays[&**name];
                    line(format!("  anvil_call({size}, {row}, {column});"));
                }
                Op::Foreign(name, _) if frames.watched.contains(&**name) => {
                    let (row, column) = source.flat(item.span.start);
                    line(format!("  anvil_at({row}, {column});"));
                }
                _ => {}
            }
            let code = instruction(item, f, types, source, frames);
            if !code.is_empty() {
                line(format!("  {code};"));
            }
        }
        line(match block.terminator.end {
            End::Jump(target) => format!("  goto b{target};"),
            End::Branch { condition, then, otherwise } => {
                format!("  if (r{condition}) goto b{then}; else goto b{otherwise};")
            }
            End::Return(Some(value)) => format!("  return r{value};"),
            End::Return(None) => "  return;".into(),
        });
    }
    out + "\n}"
}

fn instruction(item: &Instruction, f: &Function, types: &Types, source: &Source, frames: &Frames) -> String {
    let structs = &frames.structs;
    let target = |place: &Register| match &types.of[place] {
        Type::Ref(ty) => &**ty,
        ty => unreachable!("the validator rejects a place of type {ty}"),
    };
    let array = |place: &Register| target(place).array().expect("the validator accepts only arrays");
    let value = match &item.op {
        Op::Store(slot, value) => return format!("s{slot} = r{value}"),
        Op::Write(place, value) => return format!("*r{place} = r{value}"),
        Op::Fill(place, value) => {
            let Array { length, element } = array(place);
            let star = if element.is_composite() { "*" } else { "" };
            return format!("for (size_t i = 0; i < {length}; i++) r{place}->item[i] = {star}r{value}");
        }
        Op::Copy(place, source) | Op::Move(place, source) => return format!("*r{place} = *r{source}"),
        Op::Free(slot) => {
            let ty = &f.slots[*slot].ty;
            let is_value = *slot >= f.params && ty.any_length().is_none();
            return free(&if is_value { format!("(&s{slot})") } else { format!("s{slot}") }, ty, frames);
        }
        Op::Drop(place) => return free(&format!("r{place}"), target(place), frames),
        Op::Put(place, number, value) => {
            let Type::Struct(name) = target(place) else { unreachable!("only a structure has a field") };
            return format!("r{place}->mend_{} = r{value}", structs[&**name][*number].name);
        }
        Op::Empty(place, number) => {
            let ways = owned_parts(target(place), &frames.owned).iter().filter(|way| way[0] == *number);
            let places = ways.map(|way| {
                let (name, ty) = owner(way, target(place), structs);
                format!("r{place}->{name} = ({}){{0, 0}}", c_type(ty))
            });
            return places.collect::<Vec<_>>().join(";\n  ");
        }
        Op::Standard(place, number) => return format!("*r{place} = (anvil_stream){{{number}, {}}}", OPEN[*number]),
        Op::OpenFile(place, path, number) => return format!("*r{place} = anvil_open_file(r{path}, {})", *number == 1),
        Op::Expect(condition, compared) => {
            let (line, column) = source.flat(item.span.start);
            return match compared {
                None => format!("if (!r{condition}) anvil_trap(\"expectation failed\", {line}, {column})"),
                Some((op, left, right)) => format!(
                    "if (!r{condition}) anvil_expect_{}(r{left}, \"{}\", r{right}, {line}, {column})",
                    printed(&types.of[left]),
                    op.symbol()
                ),
            };
        }
        Op::New(..) | Op::Clone(_) => {
            let (made, ty) = item.result.as_ref().expect("both have a result");
            let (size, value) = match &item.op {
                Op::New(length, value) => {
                    let is_place = ty.any_length().is_some_and(Type::is_composite);
                    (format!("r{length}"), format!("{}r{value}", if is_place { "*" } else { "" }))
                }
                op => (format!("r{}.size", op.args()[0]), format!("r{}.item[i]", op.args()[0])),
            };
            let (line, column) = source.flat(item.span.start);
            return format!(
                "r{made} = ({}){{anvil_new({size}, sizeof *r{made}.item, {line}, {column}), {size}}}; \
                 for (int64_t i = 0; i < r{made}.size; i++) r{made}.item[i] = {value}",
                c_type(ty)
            );
        }
        Op::Index(place, index) if !types.needs_check(item) => {
            let dot = if target(place).any_length().is_some() { "." } else { "->" };
            format!("&r{place}{dot}item[r{index}]")
        }
        Op::Index(place, index) => {
            let (line, column) = source.flat(item.span.start);
            match target(place).array() {
                Some(array) => format!("&r{place}->item[anvil_index(r{index}, {}, {line}, {column})]", array.length),
                None => format!("&r{place}.item[anvil_index(r{index}, r{place}.size, {line}, {column})]"),
            }
        }
        Op::Part(place, number) => match target(place) {
            Type::Struct(name) => {
                let field = &structs[&**name][*number];
                format!("{}r{place}->mend_{}", if field.ty.any_length().is_some() { "" } else { "&" }, field.name)
            }
            _ => format!("&r{place}->item[{number}]"),
        },
        Op::View(place) => {
            let array = array(place);
            let ty = Type::Any(array.element.clone().into());
            format!("({}){{r{place}->item, {}}}", c_type(&ty), array.length)
        }
        Op::Bytes(text) => {
            let ty = Type::Any(Type::U8.into());
            format!("({}){{(uint8_t *)r{text}.data, (int64_t)r{text}.size}}", c_type(&ty))
        }
        Op::Length(place) => format!("r{place}.size"),
        Op::Read(place) => format!("*r{place}"),
        Op::Get(place, number) => {
            let Type::Struct(name) = target(place) else { unreachable!("only a structure has a field") };
            format!("r{place}->mend_{}", structs[&**name][*number].name)
        }
        Op::Address(slot) if *slot < f.params || f.slots[*slot].ty.any_length().is_some() => format!("s{slot}"),
        Op::Address(slot) => format!("&s{slot}"),
        Op::Result => "result".into(),
        Op::Const(value) => literal(value),
        Op::Load(slot) | Op::Take(slot) => format!("s{slot}"),
        Op::Call(name, args) => {
            let args: Vec<_> = args.iter().map(|arg| format!("r{arg}")).collect();
            format!("mend_{}({})", in_c(name), args.join(", "))
        }
        Op::Foreign(name, args) => {
            let any = |arg| types.of[arg].target().and_then(Type::any_length).is_some();
            let args: Vec<_> = args.iter().map(|arg| format!("r{arg}{}", if any(arg) { ".item" } else { "" })).collect();
            format!("anvil_c_{}({})", in_c(name), args.join(", "))
        }
        Op::IsOpen(file) => format!("r{file}->open != 0"),
        Op::Problem(file) => format!("anvil_problem(r{file})"),
        Op::Not(value) => format!("!r{value}"),
        Op::Widen(value) => format!("r{value}"),
        Op::Round(value) => format!("(double)r{value}"),
        Op::NegFraction(value) => format!("-r{value}"),
        Op::SquareRoot(value) => format!("sqrt(r{value})"),
        Op::Fraction(op, left, right) => format!("r{left} {} r{right}", op.symbol()),
        Op::Truncate(value) => {
            let (line, column) = source.flat(item.span.start);
            format!("anvil_truncate(r{value}, {line}, {column})")
        }
        Op::Narrow(value) if !types.needs_check(item) => format!("(uint8_t)r{value}"),
        Op::Narrow(value) => {
            let (line, column) = source.flat(item.span.start);
            format!("anvil_narrow(r{value}, {line}, {column})")
        }
        Op::Stop(status) => format!("anvil_stop(r{status})"),
        Op::ReadFile(..) | Op::WriteFile(..) => {
            let (line, column) = source.flat(item.span.start);
            let args: Vec<_> = item.op.args().iter().map(|arg| format!("r{arg}")).collect();
            format!("anvil_{}({}, {line}, {column})", item.op.name(), args.join(", "))
        }
        Op::Print(value) => format!("anvil_print_{}(r{value})", printed(&types.of[value])),
        Op::Neg(value) if !types.needs_check(item) => format!("-r{value}"),
        Op::Neg(value) => {
            let (line, column) = source.flat(item.span.start);
            format!("anvil_neg(r{value}, {line}, {column})")
        }
        Op::Binary(op, left, right) if op.is_arithmetic() && types.needs_check(item) => {
            let (line, column) = source.flat(item.span.start);
            format!("anvil_{}(r{left}, r{right}, {line}, {column})", op.name())
        }
        Op::Binary(op, left, right) => format!("r{left} {} r{right}", op.symbol()),
    };
    match &item.result {
        Some((register, _)) => format!("r{register} = {value}"),
        None => value,
    }
}

/// The helper that prints a value. C turns a byte into the same number.
fn printed(ty: &Type) -> &'static str {
    match ty {
        Type::I64 | Type::U8 => "i64",
        Type::F64 => "f64",
        Type::Bool => "bool",
        _ => "str",
    }
}

fn literal(value: &Constant) -> String {
    match value {
        Constant::Bool(value) => value.to_string(),
        Constant::F64(bits) => hexadecimal(*bits),
        // The digits of the smallest value do not fit before the sign applies.
        Constant::I64(i64::MIN) => "INT64_MIN".into(),
        Constant::I64(value) => format!("INT64_C({value})"),
        Constant::Str(value) => {
            // Fixed-width octal escapes keep input bytes out of C syntax.
            let mut out = String::from("(anvil_str){\"");
            for byte in value.bytes() {
                write!(out, "\\{byte:03o}").expect("writing to a string");
            }
            write!(out, "\", {}}}", value.len()).expect("writing to a string");
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// anvil-dump does not test claims, so the comparison with the Python version never sees this message.
    #[test]
    fn a_broken_claim_names_the_file() {
        let mut source = Source::default();
        source.add("a.mend", "a.mend", b"fn main() {}").unwrap();
        assert_eq!(named(WATCH, &source), WATCH);
        source.add("b.mend", "b.mend", b"").unwrap();
        let code = named(WATCH, &source);
        assert!(code.contains(r#"assumes no %s at %s%d:%d\n", anvil_callee, did, effect, "#), "{code}");
        let place = "anvil_file(anvil_line)->name, anvil_line - anvil_file(anvil_line)->before, anvil_column);";
        assert_eq!(code.matches(place).count(), 1);
    }
}
