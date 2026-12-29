.PHONY: all
all: build/peer-39.elf build/peer-37.elf

build/peer-%.elf: peer.c peer.ld
	mkdir -p build
	arm-none-eabi-gcc -mcpu=cortex-m4 -mthumb -Os -nostdlib -DRX_CHANNEL=$* -Tpeer.ld $< -o $@
