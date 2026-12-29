CUBE ?= $(HOME)/.platformio/packages/framework-stm32cubel4
HAL := $(CUBE)/Drivers/STM32L4xx_HAL_Driver
CMSIS := $(CUBE)/Drivers/CMSIS
CRT := ../canmod-gps-sim/firmware
CFLAGS := -mcpu=cortex-m4 -mthumb -Os -ffunction-sections -fdata-sections -DUSE_HAL_DRIVER -DSTM32L476xx \
          -I$(HAL)/Inc -I$(CMSIS)/Include -I$(CMSIS)/Device/ST/STM32L4xx/Include
build/composite.elf: main.c $(CRT)/startup.c $(HAL)/Src/stm32l4xx_hal_pcd.c \
                     $(HAL)/Src/stm32l4xx_hal_pcd_ex.c $(HAL)/Src/stm32l4xx_ll_usb.c $(CRT)/minimal.ld
	mkdir -p build
	arm-none-eabi-gcc $(CFLAGS) $(filter %.c,$^) -T$(CRT)/minimal.ld -nostartfiles -Wl,--gc-sections -o $@
