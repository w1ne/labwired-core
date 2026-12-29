CUBE ?= $(HOME)/.platformio/packages/framework-stm32cubeh7
HAL := $(CUBE)/Drivers/STM32H7xx_HAL_Driver
CMSIS := $(CUBE)/Drivers/CMSIS
LW := $(CUBE)/Middlewares/Third_Party/LwIP
CFLAGS := -mcpu=cortex-m7 -mthumb -Os -ffunction-sections -fdata-sections -DUSE_HAL_DRIVER \
          -I. -I$(HAL)/Inc -I$(CMSIS)/Include -I$(CMSIS)/Device/ST/STM32H7xx/Include \
          -I$(LW)/src/include -I$(LW)/system
SOURCES := main.c ../canmod-gps-sim/firmware/startup.c $(HAL)/Src/stm32h7xx_hal.c \
           $(HAL)/Src/stm32h7xx_hal_eth.c $(LW)/src/netif/ethernet.c \
           $(addprefix $(LW)/src/core/,$(addsuffix .c,def inet_chksum init ip mem memp netif pbuf raw udp tcp tcp_in tcp_out timeouts ../apps/mqtt/mqtt \
             ipv4/dhcp ipv4/etharp ipv4/icmp ipv4/ip4 ipv4/ip4_addr))
.PHONY: all
all: build/h753.elf build/h743.elf
build/h753.elf: CFLAGS += -DSTM32H753xx -DCLIENT
build/h743.elf: CFLAGS += -DSTM32H743xx
build/%.elf: $(SOURCES) ethernet.ld lwipopts.h
	mkdir -p build
	arm-none-eabi-gcc $(CFLAGS) $(SOURCES) -Tethernet.ld -nostartfiles -Wl,--gc-sections --specs=nosys.specs -o $@
