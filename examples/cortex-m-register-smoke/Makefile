# SPDX-License-Identifier: MIT
mps3-an547.elf: CPPFLAGS += -DPROBE=0x48102000
mps4-corstone320.elf: CPPFLAGS += -DPROBE=0x50004028
efr32mg22.elf: CPPFLAGS += -DPROBE=0xa0000000 -DRADIO_ALIAS
%.elf: probe.S
	arm-none-eabi-gcc $(CPPFLAGS) -mcpu=cortex-m0 -mthumb -nostdlib \
	    -Wl,-e,Reset_Handler,-Ttext=0x100,--section-start=.isr_vector=0 $< -o $@
