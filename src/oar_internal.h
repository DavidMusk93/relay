#ifndef OAR_INTERNAL_H
#define OAR_INTERNAL_H
#include "oar.h"
struct oar_store { oar_store_ops ops; void *ctx; };
#define oar_store_put(s, k, d, l) ((s)->ops.put((s)->ctx, (k), (d), (l)))
#define oar_store_get(s, k, o, l) ((s)->ops.get((s)->ctx, (k), (o), (l)))
#define oar_store_del(s, k) ((s)->ops.del((s)->ctx, (k)))
#endif
