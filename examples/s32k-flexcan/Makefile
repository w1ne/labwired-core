SDK ?= /opt/mcux-sdk-ng
DRIVER := $(firstword $(wildcard $(SDK)/drivers/flexcan/fsl_flexcan.c $(SDK)/fsl_flexcan.c))
ifeq ($(DRIVER),)
$(error Set SDK to the mcux-sdk-ng directory in hal_nxp)
endif
CFLAGS := -mcpu=cortex-m7 -mthumb -Os -DNDEBUG -ffunction-sections -fdata-sections \
          -I. -I$(SDK)/drivers/flexcan \
          -I$(SDK)/devices/MCX/MCXE/periph1 -I$(SDK)
.PHONY: all
all: build/s32k388.elf build/s32k389.elf
build/s32k388.elf: CFLAGS += -DCAN_BASE=0x40304000u -DCLIENT
build/s32k389.elf: CFLAGS += -DCAN_BASE=0x40570000u
build/%.elf: main.c ../canmod-gps-sim/firmware/startup.c $(DRIVER) flash.ld fsl_common.h MCXE31B_COMMON.h
	mkdir -p build
	arm-none-eabi-gcc $(CFLAGS) $(filter %.c,$^) -Tflash.ld -nostartfiles -Wl,--gc-sections -o $@
