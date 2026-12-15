CC ?= cc
AR ?= ar
CFLAGS ?= -O2 -g
CFLAGS += -std=gnu11 -Wall -Wextra -pthread -Iinclude -Isrc
LDFLAGS += -pthread

B := build
UOBJ := $(B)/util.o
OOBJ := $(B)/oar.o $(B)/oar_store.o
MOBJ := $(B)/mbox.o
POBJ := $(B)/mproto.o

all: $(B)/liboar.a $(B)/libmbox.a $(B)/libmproto.a $(B)/crewd

$(B):
	mkdir -p $(B)

$(B)/util.o: src/util.c src/util.h | $(B)
	$(CC) $(CFLAGS) -c $< -o $@
$(B)/oar.o: src/oar.c src/oar_internal.h include/oar.h | $(B)
	$(CC) $(CFLAGS) -c $< -o $@
$(B)/oar_store.o: src/oar_store.c src/oar_internal.h include/oar.h | $(B)
	$(CC) $(CFLAGS) -c $< -o $@
$(B)/mbox.o: src/mbox.c include/mbox.h include/oar.h | $(B)
	$(CC) $(CFLAGS) -c $< -o $@
$(B)/mproto.o: src/mproto.c include/mproto.h | $(B)
	$(CC) $(CFLAGS) -c $< -o $@

$(B)/libutil.a: $(UOBJ)
	$(AR) rcs $@ $^
$(B)/liboar.a: $(OOBJ)
	$(AR) rcs $@ $^
$(B)/libmbox.a: $(MOBJ)
	$(AR) rcs $@ $^
$(B)/libmproto.a: $(POBJ)
	$(AR) rcs $@ $^

$(B)/crewd: src/crewd.c $(B)/libmbox.a $(B)/liboar.a $(B)/libutil.a | $(B)
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lmbox -loar -lutil $(LDFLAGS)

$(B)/test_oar: tests/test_oar.c $(B)/liboar.a $(B)/libutil.a | $(B)
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -loar -lutil $(LDFLAGS)

$(B)/test_mbox: tests/test_mbox.c $(B)/libmproto.a $(B)/libutil.a $(B)/libmbox.a $(B)/liboar.a | $(B)
	$(CC) $(CFLAGS) $< -o $@ -L$(B) -lmproto -lmbox -loar -lutil $(LDFLAGS)

test: $(B)/test_oar $(B)/test_mbox
	./$(B)/test_oar
	./tests/run_mbox_test.sh

clean:
	rm -rf $(B)

.PHONY: all test clean
