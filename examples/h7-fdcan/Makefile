CUBE ?= $(HOME)/.platformio/packages/framework-stm32cubeh7
HAL := $(CUBE)/Drivers/STM32H7xx_HAL_Driver
CMSIS := $(CUBE)/Drivers/CMSIS
CRT := ../canmod-gps-sim/firmware
CFLAGS := -mcpu=cortex-m7 -mthumb -Os -ffreestanding -ffunction-sections -fdata-sections -DUSE_HAL_DRIVER \
          -I$(HAL)/Inc -I$(CMSIS)/Include -I$(CMSIS)/Device/ST/STM32H7xx/Include
.PHONY: all
all: build/h753.elf build/h743.elf
build/h753.elf: CFLAGS += -DSTM32H753xx
build/h743.elf: CFLAGS += -DSTM32H743xx
build/%.elf: main.c $(CRT)/startup.c $(HAL)/Src/stm32h7xx_hal_fdcan.c $(CRT)/minimal.ld
	mkdir -p build
	arm-none-eabi-gcc $(CFLAGS) $(filter %.c,$^) -T$(CRT)/minimal.ld -nostartfiles -Wl,--gc-sections -o $@
