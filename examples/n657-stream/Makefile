# SPDX-License-Identifier: MIT
CC = arm-none-eabi-gcc
stream.elf: main.c
	$(CC) $(CPPFLAGS) -mcpu=cortex-m55+nomve -mthumb -mfloat-abi=soft -Os -nostdlib \
	    -Wl,-e,Reset_Handler,-Ttext=0x34180410,--section-start=.isr_vector=0x34180400 $< -o $@
