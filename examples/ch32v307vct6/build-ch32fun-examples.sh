#!/usr/bin/env bash
# Build ch32fun (cnlohr/ch32fun, MIT) firmware for the CH32V307VCT6 into
# examples/ch32v307vct6/ch32fun/:
#
#   blink.elf            examples_v30x/blink, unmodified: PA3 toggled every
#                        Delay_Ms(1000), timed by the QingKe V4 64-bit SysTick.
#   debugprintfdemo.elf  examples_v30x/debugprintfdemo, unmodified: "+N" /
#                        "-N[c]" lines through the WCH-LinkE debug printf
#                        channel (DMDATA0/1 at 0xE0000380) every Delay_Ms(100).
#   fpu_math.elf         local fixture on the ch32fun startup (fpu_math.c):
#                        RV32F arithmetic in main and in the SysTick handler,
#                        results printed as bit patterns on USART1.
#   evt_r1_blink.elf     local board fixture (evt_r1_blink.c): toggles the
#                        CH32V307V-EVT-R1 LED1 connection on PD0.
#
# It also builds fpu_math.c for the host and writes its output to
# fpu_math.expected: the reference the smoke compares USART1 against.
#
# The compile and link lines are the ones ch32fun.mk emits for
# TARGET_MCU=CH32V307 with TARGET_MCU_PACKAGE=CH32V307VCT6 and its defaults
# (ENABLE_FPU=1: rv32imafc/ilp32f; -Os -flto; MCU_PACKAGE=1, TARGET_MCU_LD=3,
# TARGET_MCU_MEMORY_SPLIT=3), with the toolchain prefix made explicit.
# fpu_math.c adds -ffp-contract=off -fno-math-errno on both builds: sqrtf is
# inline (fsqrt.s) and the compiler fuses a
# multiply-add only where the source calls fmaf. ch32fun is MIT licensed, so
# the ELFs are committed; LICENSE-ch32fun carries the notice.
#
# Toolchain: riscv64-unknown-elf-gcc 13.2 (Ubuntu gcc-riscv64-unknown-elf):
#   RISCV_PREFIX=~/tools/riscv64-deb/root/usr \
#   NEWLIB=~/tools/riscv64-deb/root/usr/lib/picolibc/riscv64-unknown-elf/include
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
here="${repo_root}/examples/ch32v307vct6"
out_dir="${here}/ch32fun"
mkdir -p "${out_dir}"

ch32fun_commit="b28d285460ce052a179dba8f4a22c6f73ff8e328"
src="${CH32FUN_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/labwired/ch32fun-${ch32fun_commit}}"
prefix="${RISCV_PREFIX:-/usr}/bin/riscv64-unknown-elf-"
newlib="${NEWLIB:-/usr/include/newlib}"

if [[ ! -f "${src}/ch32fun/ch32fun.c" ]]; then
  rm -rf "${src}"
  git init -q "${src}"
  git -C "${src}" fetch -q --depth 1 https://github.com/cnlohr/ch32fun.git "${ch32fun_commit}"
  git -C "${src}" checkout -q FETCH_HEAD
fi
cp "${src}/LICENSE" "${out_dir}/LICENSE-ch32fun"

ld="$(mktemp)"
host="$(mktemp)"
trap 'rm -f "${ld}" "${host}"' EXIT
"${prefix}gcc" -E -P -x c -DTARGET_MCU=CH32V307 -DMCU_PACKAGE=1 -DTARGET_MCU_LD=3 \
  -DTARGET_MCU_MEMORY_SPLIT=3 "${src}/ch32fun/ch32fun.ld" > "${ld}"

build() {
  local name="$1" source="$2" include="$3"
  shift 3
  "${prefix}gcc" -o "${out_dir}/${name}.elf" \
    "${src}/ch32fun/ch32fun.c" "${source}" \
    -g -Os -flto -ffunction-sections -fdata-sections -fmessage-length=0 \
    -msmall-data-limit=8 -fno-tree-loop-distribute-patterns \
    -march=rv32imafc -mabi=ilp32f -DCH32V30x=1 -DTARGET_MCU_MEMORY_SPLIT=3 \
    -DCH32V30x_D8C -static-libgcc "$@" \
    -I"${newlib}" -I"${src}/extralibs" -I"${src}/ch32fun" -nostdlib \
    -I"${include}" -Wall \
    -lgcc -T "${ld}" -Wl,--gc-sections -lgcc \
    -ffile-prefix-map="${src}"=ch32fun
  "${prefix}strip" --strip-debug "${out_dir}/${name}.elf"
  chmod 0644 "${out_dir}/${name}.elf"
  "${prefix}size" "${out_dir}/${name}.elf"
}

for name in blink debugprintfdemo; do
  build "${name}" "${src}/examples_v30x/${name}/${name}.c" "${src}/examples_v30x/${name}"
done
build fpu_math "${here}/fpu_math.c" "${src}/examples_v30x/blink" -ffp-contract=off -fno-math-errno
build evt_r1_blink "${here}/evt_r1_blink.c" "${src}/examples_v30x/blink"

"${HOSTCC:-cc}" -O2 -ffp-contract=off -fno-math-errno -o "${host}" "${here}/fpu_math.c" -lm
"${host}" > "${here}/fpu_math.expected"
