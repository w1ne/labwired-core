// EFR32MG24 Renode-onboarding smoke. Exercises the CMU configuration lock,
// keeps the USART0 banner, checks USART0 enable status and internal loopback,
// exercises PB02 GPIO, then TIMER0 (0x4004_8000, NVIC line 4) and TIMER1
// (0x4004_C000, NVIC line 5).
// Bases, IRQ numbers, CMU_CLKEN0 bits, CMU_LOCK/STATUS, USART_TypeDef and
// TIMER_CNTWIDTH = 32 come from the Silicon Labs `efr32mg24b220f1536im48.h`,
// `efr32mg24_cmu.h`, `efr32mg24_usart.h` and `efr32mg24_timer.h` headers;
// Renode's efr32xg24.repl maps the same blocks (it declares `width: 16`,
// the header says 32, and the profile follows the header).
// These checks exercise LabWired models. They are not hardware validation.
//
// CMU: a LOCK write other than the unlock key 0x93F7 sets STATUS.LOCK and
// drops CLKEN0 writes, so GPIO stays unclocked; the key clears STATUS.LOCK,
// LOCK reads 0, and the CLKEN0 write then sticks. The model drops the store
// to an unclocked GPIO register. That unclocked-access behaviour is a model
// assumption, not measured on an MG24 die.
// USART0: CMD.TXEN/RXEN/RXDIS drive STATUS.TXENS/RXENS, CLKDIV reads back,
// and with CTRL.LOOPBK and the receiver enabled a TXDATA character returns
// through RXDATA; CMD.CLEARRX empties RX; with the receiver disabled no
// character arrives. The banner is written through TXDATA (+0x3C).
// GPIO: PB02 push-pull with the DOUT SET/CLR/TGL aliases and DIN following;
// in DISABLED mode a set DOUT does not reach DIN; in WIREDANDPULLUP a released
// pin reads the pull-up and a driven-low pin reads 0.
//
// 1. TIMER0 holds a 32-bit TOP and CNT.
// 2. 19 MHz / (PRESC + 1) = 1 MHz: START sets STATUS.RUNNING and CNT advances.
// 3. TOP = 99 with IEN.OF: the overflow reaches the core through NVIC line 4
//    three times; the handler clears IF.OF through the +0x2000 CLR alias.
// 4. A direct IF store does not clear a flag (Series-2 has no IFC); the CLR
//    alias does.
// 5. TIMER1 with NVIC line 5 disabled: IF.OF with IEN clear does not pend the
//    line, setting IEN pends it, and clearing IF lets ICPR release it.
//
// Bare-register, no HAL.

#![no_std]
#![no_main]

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, Ordering};
use cortex_m_rt::{entry, exception};
use panic_halt as _;

// EFR32 Series-2 CMU and USART0 register map, as used by the imported xG24 REPL.
const CMU_STATUS: *const u32 = 0x4000_8008 as *const u32;
const CMU_LOCK: *mut u32 = 0x4000_8010 as *mut u32;
const CMU_CLKEN0: *mut u32 = 0x4000_8064 as *mut u32;
const CMU_STATUS_LOCK: u32 = 1 << 31;
const CMU_LOCK_UNLOCK: u32 = 0x93F7;
const CMU_CLKEN0_GPIO: u32 = 1 << 26;
const CMU_CLKEN0_TIMER0: u32 = 1 << 4;
const CMU_CLKEN0_TIMER1: u32 = 1 << 5;
const CMU_CLKEN0_USART0: u32 = 1 << 9;

const USART0_BASE: usize = 0x4005_C000;
const USART0_EN: *mut u32 = (USART0_BASE + 0x04) as *mut u32;
const USART0_CTRL: *mut u32 = (USART0_BASE + 0x08) as *mut u32;
const USART0_CMD: *mut u32 = (USART0_BASE + 0x14) as *mut u32;
const USART0_STATUS: *const u32 = (USART0_BASE + 0x18) as *const u32;
const USART0_CLKDIV: *mut u32 = (USART0_BASE + 0x1C) as *mut u32;
const USART0_RXDATA: *const u32 = (USART0_BASE + 0x24) as *const u32;
const USART0_TXDATA: *mut u32 = (USART0_BASE + 0x3C) as *mut u32;

const USART_CTRL_LOOPBK: u32 = 1 << 1;
const USART_CMD_RXEN: u32 = 1 << 0;
const USART_CMD_RXDIS: u32 = 1 << 1;
const USART_CMD_TXEN: u32 = 1 << 2;
const USART_CMD_CLEARRX: u32 = 1 << 11;
const USART_STATUS_RXENS: u32 = 1 << 0;
const USART_STATUS_TXENS: u32 = 1 << 1;
const USART_STATUS_TXBL: u32 = 1 << 6;
const USART_STATUS_RXDATAV: u32 = 1 << 7;
const USART0_CLKDIV_115200: u32 = 2384;

// TIMER_TypeDef offsets; +0x1000 is the SET alias, +0x2000 the CLR alias.
const TIMER0_BASE: usize = 0x4004_8000;
const TIMER1_BASE: usize = 0x4004_C000;
const GPIOB_BASE: usize = 0x4003_C060;
const GPIOB_MODEL: *mut u32 = (GPIOB_BASE + 0x04) as *mut u32;
const GPIOB_DOUT: *const u32 = (GPIOB_BASE + 0x10) as *const u32;
const GPIOB_DIN: *const u32 = (GPIOB_BASE + 0x14) as *const u32;
const GPIOB_DOUT_SET: *mut u32 = (GPIOB_BASE + 0x1010) as *mut u32;
const GPIOB_DOUT_CLR: *mut u32 = (GPIOB_BASE + 0x2010) as *mut u32;
const GPIOB_DOUT_TGL: *mut u32 = (GPIOB_BASE + 0x3010) as *mut u32;
const GPIOB_PIN2: u32 = 1 << 2;
const GPIOB_PIN2_PUSHPULL: u32 = 4 << (2 * 4);
const GPIOB_PIN2_DISABLED: u32 = 0;
const GPIOB_PIN2_WIREDANDPULLUP: u32 = 10 << (2 * 4);
const T_CFG: usize = 0x04;
const T_CMD: usize = 0x0C;
const T_STATUS: usize = 0x10;
const T_IF: usize = 0x14;
const T_IEN: usize = 0x18;
const T_TOP: usize = 0x1C;
const T_CNT: usize = 0x24;
const T_EN: usize = 0x30;
const ALIAS_SET: usize = 0x1000;
const ALIAS_CLR: usize = 0x2000;

const CFG_PRESC_SHIFT: u32 = 18;
// HFRCODPLL_STARTUP_FREQ = 19 MHz; PRESC = 18 gives a 1 MHz count.
const PRESC_1MHZ: u32 = 18;
const CMD_START: u32 = 1 << 0;
const CMD_STOP: u32 = 1 << 1;
const STATUS_RUNNING: u32 = 1 << 0;
const IF_OF: u32 = 1 << 0;

const TIMER0_IRQN: i16 = 4;
const TIMER1_IRQN: i16 = 5;
const NVIC_ISER0: *mut u32 = 0xE000_E100 as *mut u32;
const NVIC_ICER0: *mut u32 = 0xE000_E180 as *mut u32;
const NVIC_ISPR0: *mut u32 = 0xE000_E200 as *mut u32;
const NVIC_ICPR0: *mut u32 = 0xE000_E280 as *mut u32;
const TIMER0_NVIC_BIT: u32 = 1 << TIMER0_IRQN;
const TIMER1_NVIC_BIT: u32 = 1 << TIMER1_IRQN;

static TIMER0_IRQS: AtomicU32 = AtomicU32::new(0);

fn reg(base: usize, offset: usize) -> *mut u32 {
    (base + offset) as *mut u32
}

fn rd(base: usize, offset: usize) -> u32 {
    unsafe { read_volatile(reg(base, offset)) }
}

fn wr(base: usize, offset: usize, value: u32) {
    unsafe { write_volatile(reg(base, offset), value) }
}

fn putc(byte: u8) {
    unsafe {
        while read_volatile(USART0_STATUS) & USART_STATUS_TXBL == 0 {}
        write_volatile(USART0_TXDATA, byte as u32);
    }
}

fn puts(s: &[u8]) {
    for byte in s {
        putc(*byte);
    }
}

fn put_kv(key: &[u8], value: u32) {
    putc(b' ');
    puts(key);
    putc(b'=');
    let mut buf = [0u8; 10];
    let mut n = value;
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    puts(&buf[i..]);
}

fn bit(cond: bool) -> u32 {
    cond as u32
}

fn status_line(ok: bool) {
    puts(if ok { b" ok\r\n" } else { b" FAIL\r\n" });
}

fn usart_status() -> u32 {
    unsafe { read_volatile(USART0_STATUS) }
}

fn spin(n: u32) {
    for _ in 0..n {
        core::hint::spin_loop();
    }
}

#[exception]
unsafe fn DefaultHandler(irqn: i16) {
    if irqn == TIMER0_IRQN {
        wr(TIMER0_BASE, ALIAS_CLR + T_IF, IF_OF);
        TIMER0_IRQS.fetch_add(1, Ordering::SeqCst);
    }
}

#[entry]
fn main() -> ! {
    // CMU configuration lock. The CMU itself has no clock gate.
    let clocks = CMU_CLKEN0_GPIO | CMU_CLKEN0_USART0 | CMU_CLKEN0_TIMER0 | CMU_CLKEN0_TIMER1;
    unsafe {
        write_volatile(CMU_LOCK, 0);
        write_volatile(CMU_CLKEN0, clocks);
    }
    let cmu_locked = bit(unsafe { read_volatile(CMU_STATUS) } & CMU_STATUS_LOCK != 0);
    let cmu_dropped = bit(unsafe { read_volatile(CMU_CLKEN0) } == 0);
    unsafe { write_volatile(GPIOB_MODEL, GPIOB_PIN2_PUSHPULL) };
    let gpio_gated = bit(unsafe { read_volatile(GPIOB_MODEL) } == 0);
    unsafe { write_volatile(CMU_LOCK, CMU_LOCK_UNLOCK) };
    let cmu_unlocked = bit(unsafe { read_volatile(CMU_STATUS) } & CMU_STATUS_LOCK == 0);
    let cmu_key_hidden = bit(unsafe { read_volatile(CMU_LOCK) } == 0);
    unsafe { write_volatile(CMU_CLKEN0, clocks) };
    let cmu_clken = bit(unsafe { read_volatile(CMU_CLKEN0) } == clocks);

    let txens_before = bit(usart_status() & USART_STATUS_TXENS == 0);
    unsafe {
        write_volatile(USART0_EN, 1);
        write_volatile(USART0_CLKDIV, USART0_CLKDIV_115200);
        write_volatile(USART0_CMD, USART_CMD_TXEN);
    }
    let txens = bit(txens_before == 1 && usart_status() & USART_STATUS_TXENS != 0);

    puts(b"EFR32MG24 Cortex-M33 USART0 smoke\r\n");
    puts(b"cmu");
    put_kv(b"lock", cmu_locked);
    put_kv(b"dropped", cmu_dropped);
    put_kv(b"gated", gpio_gated);
    put_kv(b"unlock", cmu_unlocked);
    put_kv(b"keyro", cmu_key_hidden);
    put_kv(b"clken", cmu_clken);
    status_line(
        cmu_locked == 1
            && cmu_dropped == 1
            && gpio_gated == 1
            && cmu_unlocked == 1
            && cmu_key_hidden == 1
            && cmu_clken == 1,
    );

    // USART0 receiver enable status and internal loopback. The looped
    // characters '<' and '>' also leave on TX, so they appear in the line.
    puts(b"usart");
    let clkdiv = bit(unsafe { read_volatile(USART0_CLKDIV) } == USART0_CLKDIV_115200);
    let rx_off = bit(usart_status() & USART_STATUS_RXENS == 0);
    unsafe {
        write_volatile(USART0_CTRL, USART_CTRL_LOOPBK);
        write_volatile(USART0_CMD, USART_CMD_RXEN);
    }
    let rxens = bit(usart_status() & USART_STATUS_RXENS != 0);
    let rx_empty = usart_status() & USART_STATUS_RXDATAV == 0;
    putc(b'<');
    let rx_valid = usart_status() & USART_STATUS_RXDATAV != 0;
    let looped = bit(rx_empty
        && rx_valid
        && unsafe { read_volatile(USART0_RXDATA) } & 0xFF == u32::from(b'<'));
    putc(b'>');
    let rx_pending = usart_status() & USART_STATUS_RXDATAV != 0;
    unsafe { write_volatile(USART0_CMD, USART_CMD_CLEARRX) };
    let cleared = bit(rx_pending && usart_status() & USART_STATUS_RXDATAV == 0);
    unsafe { write_volatile(USART0_CMD, USART_CMD_RXDIS) };
    let rx_disabled = usart_status() & USART_STATUS_RXENS == 0;
    putc(b' ');
    let rx_blocked = bit(rx_disabled && usart_status() & USART_STATUS_RXDATAV == 0);
    unsafe { write_volatile(USART0_CTRL, 0) };
    puts(b"txens");
    putc(b'=');
    putc(b'0' + txens as u8);
    put_kv(b"clkdiv", clkdiv);
    put_kv(b"rxoff", rx_off);
    put_kv(b"rxens", rxens);
    put_kv(b"loop", looped);
    put_kv(b"clearrx", cleared);
    put_kv(b"rxdis", rx_blocked);
    status_line(
        txens == 1
            && clkdiv == 1
            && rx_off == 1
            && rxens == 1
            && looped == 1
            && cleared == 1
            && rx_blocked == 1,
    );

    // PB02 is LED0 on the BRD4186C. Configure the Series-2 MODE field and
    // exercise DOUT's SET/TGL/CLR aliases. DIN must follow the driven output
    // level, and the smoke script watches PB02 for the real transitions.
    unsafe {
        write_volatile(GPIOB_MODEL, GPIOB_PIN2_PUSHPULL);
        write_volatile(GPIOB_DOUT_CLR, GPIOB_PIN2);
        write_volatile(GPIOB_DOUT_SET, GPIOB_PIN2);
    }
    let gpio_mode = bit(unsafe { read_volatile(GPIOB_MODEL) } == GPIOB_PIN2_PUSHPULL);
    let gpio_set = bit(unsafe { read_volatile(GPIOB_DOUT) } & GPIOB_PIN2 != 0);
    let gpio_din_high = bit(unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 != 0);
    unsafe { write_volatile(GPIOB_DOUT_TGL, GPIOB_PIN2) };
    let gpio_toggle = bit(unsafe { read_volatile(GPIOB_DOUT) } & GPIOB_PIN2 == 0);
    let gpio_din_low = bit(unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 == 0);
    unsafe {
        write_volatile(GPIOB_DOUT_SET, GPIOB_PIN2);
    }
    let gpio_set_again = bit(unsafe { read_volatile(GPIOB_DOUT) } & GPIOB_PIN2 != 0);
    unsafe { write_volatile(GPIOB_DOUT_CLR, GPIOB_PIN2) };
    let gpio_clear = bit(unsafe { read_volatile(GPIOB_DOUT) } & GPIOB_PIN2 == 0);
    let gpio_din_low_after_clear = bit(unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 == 0);

    // DISABLED: the input buffer is off, so a set DOUT does not reach DIN.
    unsafe {
        write_volatile(GPIOB_MODEL, GPIOB_PIN2_DISABLED);
        write_volatile(GPIOB_DOUT_SET, GPIOB_PIN2);
    }
    let gpio_disabled = bit(unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 == 0);
    // WIREDANDPULLUP: DOUT=1 releases the pin onto the pull-up; DOUT=0 drives
    // it low.
    unsafe { write_volatile(GPIOB_MODEL, GPIOB_PIN2_WIREDANDPULLUP) };
    let released_high = unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 != 0;
    unsafe { write_volatile(GPIOB_DOUT_CLR, GPIOB_PIN2) };
    let driven_low = unsafe { read_volatile(GPIOB_DIN) } & GPIOB_PIN2 == 0;
    let gpio_wired_and = bit(released_high && driven_low);
    unsafe { write_volatile(GPIOB_MODEL, GPIOB_PIN2_PUSHPULL) };

    puts(b"gpio");
    put_kv(b"mode", gpio_mode);
    put_kv(b"set", gpio_set);
    put_kv(b"din_hi", gpio_din_high);
    put_kv(b"tgl", gpio_toggle);
    put_kv(b"din_lo", gpio_din_low);
    put_kv(b"set2", gpio_set_again);
    put_kv(b"clr", gpio_clear);
    put_kv(b"dis", gpio_disabled);
    put_kv(b"wand", gpio_wired_and);
    status_line(
        gpio_mode == 1
            && gpio_set == 1
            && gpio_din_high == 1
            && gpio_toggle == 1
            && gpio_din_low == 1
            && gpio_set_again == 1
            && gpio_clear == 1
            && gpio_din_low_after_clear == 1
            && gpio_disabled == 1
            && gpio_wired_and == 1,
    );

    // 1. Counter width. CFG is written while EN is clear, as on silicon.
    let t0 = TIMER0_BASE;
    wr(t0, T_CFG, PRESC_1MHZ << CFG_PRESC_SHIFT);
    wr(t0, T_EN, 1);
    wr(t0, T_TOP, 0xFFFF_FFFF);
    wr(t0, T_CNT, 0x1234_5678);
    let w32 = (rd(t0, T_TOP) == 0xFFFF_FFFF && rd(t0, T_CNT) == 0x1234_5678) as u32;

    // 2. The counter runs.
    wr(t0, T_CNT, 0);
    wr(t0, T_CMD, CMD_START);
    let run = (rd(t0, T_STATUS) & STATUS_RUNNING != 0) as u32;
    spin(2000);
    let cnt = (rd(t0, T_CNT) > 0) as u32;
    wr(t0, T_CMD, CMD_STOP);
    let stop = (rd(t0, T_STATUS) & STATUS_RUNNING == 0) as u32;

    // 3. Three overflow interrupts through NVIC line 4.
    wr(t0, T_TOP, 99);
    wr(t0, T_CNT, 0);
    wr(t0, ALIAS_CLR + T_IF, 0xFFFF_FFFF);
    wr(t0, T_IEN, IF_OF);
    unsafe { write_volatile(NVIC_ISER0, TIMER0_NVIC_BIT) };
    wr(t0, T_CMD, CMD_START);
    let mut guard = 0u32;
    while TIMER0_IRQS.load(Ordering::SeqCst) < 3 && guard < 200_000 {
        guard += 1;
    }
    wr(t0, T_CMD, CMD_STOP);
    wr(t0, T_IEN, 0);
    unsafe { write_volatile(NVIC_ICER0, TIMER0_NVIC_BIT) };
    let irq = TIMER0_IRQS.load(Ordering::SeqCst);

    // 4. A direct IF store keeps the flag; the CLR alias clears it.
    wr(t0, ALIAS_SET + T_IF, IF_OF);
    wr(t0, T_IF, 0xFFFF_FFFF);
    let direct_kept = (rd(t0, T_IF) & IF_OF != 0) as u32;
    wr(t0, ALIAS_CLR + T_IF, IF_OF);
    let alias_clr = (rd(t0, T_IF) & IF_OF == 0) as u32;

    // 5. TIMER1 overflow level with NVIC line 5 disabled.
    let t1 = TIMER1_BASE;
    unsafe {
        write_volatile(NVIC_ICER0, TIMER1_NVIC_BIT);
        write_volatile(NVIC_ICPR0, TIMER1_NVIC_BIT);
    }
    wr(t1, T_CFG, PRESC_1MHZ << CFG_PRESC_SHIFT);
    wr(t1, T_EN, 1);
    wr(t1, T_TOP, 9);
    wr(t1, T_IEN, 0);
    wr(t1, T_CMD, CMD_START);
    let mut guard = 0u32;
    while rd(t1, T_IF) & IF_OF == 0 && guard < 100_000 {
        guard += 1;
    }
    wr(t1, T_CMD, CMD_STOP);
    let of = (rd(t1, T_IF) & IF_OF != 0) as u32;
    let masked = (unsafe { read_volatile(NVIC_ISPR0) } & TIMER1_NVIC_BIT == 0) as u32;
    wr(t1, T_IEN, IF_OF);
    let pend = (unsafe { read_volatile(NVIC_ISPR0) } & TIMER1_NVIC_BIT != 0) as u32;
    wr(t1, ALIAS_CLR + T_IF, IF_OF);
    unsafe { write_volatile(NVIC_ICPR0, TIMER1_NVIC_BIT) };
    let rel = (unsafe { read_volatile(NVIC_ISPR0) } & TIMER1_NVIC_BIT == 0) as u32;
    wr(t1, T_IEN, 0);

    puts(b"timers");
    put_kv(b"w32", w32);
    put_kv(b"run", run);
    put_kv(b"cnt", cnt);
    put_kv(b"stop", stop);
    put_kv(b"irq", irq);
    put_kv(b"direct_kept", direct_kept);
    put_kv(b"alias_clr", alias_clr);
    put_kv(b"t1of", of);
    put_kv(b"t1masked", masked);
    put_kv(b"t1pend", pend);
    put_kv(b"t1rel", rel);
    let ok = w32 == 1
        && run == 1
        && cnt == 1
        && stop == 1
        && irq == 3
        && direct_kept == 1
        && alias_clr == 1
        && of == 1
        && masked == 1
        && pend == 1
        && rel == 1;
    status_line(ok);

    loop {
        core::hint::spin_loop();
    }
}
