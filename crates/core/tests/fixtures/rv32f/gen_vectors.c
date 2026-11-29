// Golden-vector generator for the RV32F arithmetic in
// crates/core/src/cpu/riscv_fpu.rs. It runs each operation on the host's
// IEEE 754 hardware (x86-64 SSE/FMA, which detects tininess after rounding,
// as RISC-V does) under each <fenv.h> rounding mode and prints
//
//   <op> <rm> <a> <b> <c> <result> <fflags>
//
// with all values as hex bit patterns. Up to four records are grouped per line and
// separated by `; `. rm and fflags use the RISC-V
// encodings (rm 0 RNE, 1 RTZ, 2 RDN, 3 RUP; fflags NV 0x10, DZ 0x08, OF 0x04,
// UF 0x02, NX 0x01). A NaN result is printed as the RISC-V canonical NaN.
// Float-to-integer vectors are limited to in-range inputs (non-negative ones
// for the unsigned conversion), where x86 and RISC-V agree; saturation and
// round-to-nearest-max-magnitude (which <fenv.h> lacks) are covered by
// hand-written tests.
//
//   gcc -O1 -frounding-math -mfma -o gen_vectors gen_vectors.c -lm
//   ./gen_vectors 40 1 > vectors.txt        # <cases per op and mode> <seed>
#include <fenv.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#pragma STDC FENV_ACCESS ON

static uint64_t state;

static uint32_t rnd(void) {
  state = state * 6364136223846793005ULL + 1442695040888963407ULL;
  return (uint32_t)(state >> 32);
}

static const uint32_t special[] = {
    0x00000000, 0x80000000, 0x00000001, 0x80000001, 0x007fffff, 0x00800000,
    0x00800001, 0x3f800000, 0xbf800000, 0x3f7fffff, 0x3f800001, 0x40000000,
    0x7f7fffff, 0xff7fffff, 0x7f800000, 0xff800000, 0x7fc00000, 0x7fa00000,
    0x33800000, 0x4b800000, 0x4f000000, 0x3effffff, 0x3f000000, 0x3fc00000,
    0x40200000, 0x00ffffff, 0x01000000, 0x7e800000, 0x34000000, 0x0d800000,
};

static uint32_t pick(void) {
  uint32_t r = rnd();
  switch (r % 8) {
  case 0:
    return special[rnd() % (sizeof special / sizeof special[0])];
  case 1: // near 1.0, so sums cancel and products round
    return 0x3f800000 + (rnd() % 64) - 32 + ((rnd() & 1u) << 31);
  case 2: // subnormal and smallest normal range
    return (rnd() % 0x01800000) | ((rnd() & 1u) << 31);
  case 3: // close to overflow
    return 0x7e000000 + (rnd() % 0x01800000) + ((rnd() & 1u) << 31);
  case 4: // small integers and halves
    {
      float f = (float)((int)(rnd() % 4096) - 2048) / 2.0f;
      uint32_t u;
      memcpy(&u, &f, 4);
      return u;
    }
  default:
    return rnd();
  }
}

static float f(uint32_t u) {
  float x;
  memcpy(&x, &u, 4);
  return x;
}

static uint32_t u(float x) {
  uint32_t v;
  memcpy(&v, &x, 4);
  return isnan(x) ? 0x7fc00000u : v;
}

static unsigned flags(void) {
  int e = fetestexcept(FE_ALL_EXCEPT);
  return (e & FE_INVALID ? 0x10 : 0) | (e & FE_DIVBYZERO ? 0x08 : 0) |
         (e & FE_OVERFLOW ? 0x04 : 0) | (e & FE_UNDERFLOW ? 0x02 : 0) |
         (e & FE_INEXACT ? 0x01 : 0);
}

int main(int argc, char **argv) {
  static const int modes[] = {FE_TONEAREST, FE_TOWARDZERO, FE_DOWNWARD, FE_UPWARD};
  static const char *ops[] = {"add", "sub", "mul", "div", "sqrt", "fma",
                              "f2i", "f2u", "i2f", "u2f"};
  int cases = argc > 1 ? atoi(argv[1]) : 40;
  unsigned emitted = 0;
  state = argc > 2 ? strtoull(argv[2], 0, 0) : 1;
  for (int op = 0; op < 10; op++) {
    for (int rm = 0; rm < 4; rm++) {
      for (int i = 0; i < cases; i++) {
        volatile uint32_t a = pick(), b = pick(), c = pick();
        if (op >= 8) // integer operand: mix small and full-range values
          a = (rnd() & 1) ? rnd() : (rnd() % 0x02000002) - 0x01000001;
        volatile float x = f(a), y = f(b), z = f(c);
        volatile float r = 0;
        uint32_t out;
        if (op == 6 && !(fabsf(x) < 2147483648.0f))
          continue;
        if (op == 7 && !(x >= 0.0f && x < 4294967296.0f))
          continue;
        fesetround(modes[rm]);
        feclearexcept(FE_ALL_EXCEPT);
        switch (op) {
        case 0: r = x + y; out = u(r); break;
        case 1: r = x - y; out = u(r); break;
        case 2: r = x * y; out = u(r); break;
        case 3: r = x / y; out = u(r); break;
        case 4: r = sqrtf(x); out = u(r); break;
        case 5: r = fmaf(x, y, z); out = u(r); break;
        case 6: out = (uint32_t)(int32_t)lrintf(x); break;
        case 7: out = (uint32_t)llrintf(x); break;
        case 8: r = (float)(int32_t)a; out = u(r); break;
        default: r = (float)(uint32_t)a; out = u(r); break;
        }
        unsigned fl = flags();
        fesetround(FE_TONEAREST);
        if (emitted > 0 && emitted % 4 != 0)
          fputs("; ", stdout);
        printf("%s %d %08x %08x %08x %08x %02x", ops[op], rm, (unsigned)a,
               (unsigned)b, (unsigned)c, (unsigned)out, fl);
        if (++emitted % 4 == 0)
          putchar('\n');
      }
    }
  }
  if (emitted % 4 != 0)
    putchar('\n');
  return 0;
}
