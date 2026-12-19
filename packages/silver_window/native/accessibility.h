// A single ATK root owns the live windows. Detached objects may still be
// held by the bridge, but have no path back to a freed Window.
#include <atk-bridge.h>
#include <atk/atk.h>
typedef struct Access {
  AtkObject base;
  GPtrArray *children;
  Window *window;
  unsigned id, tag, flags, next;
  int x, y, width, height;
  bool stale;
} Access;
typedef AtkObjectClass AccessClass;
enum {
  INACTIVE = 1,
  FOCUSED = 2,
  CHECKED = 4,
  ACTIVATABLE = 8,
  FOCUSABLE = 16
};
static int actions(AtkAction *a) {
  Access *n = (Access *)a;
  return n->window && (n->flags & ACTIVATABLE) ? 1 : 0;
}
static const char *action_name(AtkAction *a, int i) {
  return i == 0 && actions(a) ? "activate" : NULL;
}
static gboolean activate(AtkAction *a, int i) {
  Access *n = (Access *)a;
  if (!action_name(a, i) || (n->flags & INACTIVE) || n->window->count >= 255)
    return FALSE;
  emit(n->window, 18, (int)n->id, (int)n->tag, 0, NULL);
  return TRUE;
}
static void action_iface(AtkActionIface *i) {
  i->get_n_actions = actions;
  i->get_name = action_name;
  i->do_action = activate;
}
static void extents(AtkComponent *obj, int *x, int *y, int *w, int *h,
                    AtkCoordType coord) {
  Access *n = (Access *)obj;
  Access *p = coord == ATK_XY_PARENT
                  ? (Access *)atk_object_get_parent(ATK_OBJECT(n))
                  : NULL;
  *x = n->x - (p ? p->x : 0);
  *y = n->y - (p ? p->y : 0);
  *w = n->width;
  *h = n->height;
}
static void component_iface(AtkComponentIface *i) { i->get_extents = extents; }
G_DEFINE_TYPE_WITH_CODE(Access, silver_access, ATK_TYPE_OBJECT,
                        G_IMPLEMENT_INTERFACE(ATK_TYPE_ACTION, action_iface)
                            G_IMPLEMENT_INTERFACE(ATK_TYPE_COMPONENT,
                                                  component_iface))
static void silver_access_init(Access *n) {
  n->children = g_ptr_array_new_with_free_func(g_object_unref);
}
static void finalize_access(GObject *obj) {
  g_ptr_array_unref(((Access *)obj)->children);
  G_OBJECT_CLASS(silver_access_parent_class)->finalize(obj);
}
static int child_count(AtkObject *obj) {
  return ((Access *)obj)->children->len;
}
static AtkObject *child_ref(AtkObject *obj, int i) {
  GPtrArray *a = ((Access *)obj)->children;
  return i >= 0 && (unsigned)i < a->len ? g_object_ref(a->pdata[i]) : NULL;
}
static int child_index(AtkObject *obj) {
  Access *p = (Access *)atk_object_get_parent(obj);
  unsigned at;
  return p && g_ptr_array_find(p->children, obj, &at) ? (int)at : -1;
}
static AtkStateSet *states(AtkObject *obj) {
  Access *n = (Access *)obj;
  AtkStateSet *s = atk_state_set_new();
  if (n->stale) {
    atk_state_set_add_state(s, ATK_STATE_DEFUNCT);
    return s;
  }
  atk_state_set_add_state(s, ATK_STATE_VISIBLE);
  atk_state_set_add_state(s, ATK_STATE_SHOWING);
  if (!(n->flags & INACTIVE)) {
    atk_state_set_add_state(s, ATK_STATE_ENABLED);
    atk_state_set_add_state(s, ATK_STATE_SENSITIVE);
  }
  if (n->flags & FOCUSED)
    atk_state_set_add_state(s, ATK_STATE_FOCUSED);
  if (n->flags & CHECKED)
    atk_state_set_add_state(s, ATK_STATE_CHECKED);
  if (n->flags & FOCUSABLE)
    atk_state_set_add_state(s, ATK_STATE_FOCUSABLE);
  return s;
}
static void silver_access_class_init(AccessClass *cls) {
  G_OBJECT_CLASS(cls)->finalize = finalize_access;
  cls->get_n_children = child_count;
  cls->ref_child = child_ref;
  cls->get_index_in_parent = child_index;
  cls->ref_state_set = states;
}
static Access *new_node(Window *w, unsigned id, AtkRole role,
                        const char *name) {
  Access *n = g_object_new(silver_access_get_type(), NULL);
  n->window = w;
  n->id = id;
  atk_object_initialize(ATK_OBJECT(n), NULL);
  atk_object_set_role(ATK_OBJECT(n), role);
  atk_object_set_name(ATK_OBJECT(n), name);
  return n;
}
static void attach_node(Access *p, Access *n) {
  g_ptr_array_add(p->children, n);
  atk_object_set_parent(ATK_OBJECT(n), ATK_OBJECT(p));
  g_signal_emit_by_name(p, "children-changed::add", p->children->len - 1, n);
}
static void detach_node(Access *p, unsigned i) {
  Access *n = g_ptr_array_steal_index(p->children, i);
  n->window = NULL;
  n->stale = true;
  while (n->children->len)
    detach_node(n, n->children->len - 1);
  atk_object_set_parent(ATK_OBJECT(n), NULL);
  g_signal_emit_by_name(p, "children-changed::remove", i, n);
  atk_object_notify_state_change(ATK_OBJECT(n), ATK_STATE_DEFUNCT, TRUE);
  g_object_unref(n);
}
static Access *application;
static AtkObject *get_application(void) { return ATK_OBJECT(application); }
static const char *toolkit(void) { return "Silver"; }
static const char *version(void) { return "0.1"; }
static void close_access(Window *w) {
  if (!w->accessibility)
    return;
  int i = child_index(ATK_OBJECT(w->accessibility));
  if (i >= 0)
    detach_node(application, i);
  g_hash_table_unref(w->accessible_nodes);
  w->accessibility = NULL;
}
int sw_accessibility(Window *w, int enable) {
  if (!enable) {
    close_access(w);
    return 0;
  }
  if (w->accessibility)
    return 1;
  if (!application) {
    if (g_strcmp0(getenv("NO_AT_BRIDGE"), "1") == 0)
      return 0;
    if (atk_get_root())
      return 0;
    AtkUtilClass *u = g_type_class_ref(ATK_TYPE_UTIL);
    u->get_root = get_application;
    u->get_toolkit_name = toolkit;
    u->get_toolkit_version = version;
    application = new_node(NULL, 0, ATK_ROLE_APPLICATION, w->caption.title);
    int status = atk_bridge_adaptor_init(NULL, NULL);
    if (w->clock.trace)
      fprintf(stderr, "Silver ATK bridge %d\n", status);
    if (status != 0) {
      g_clear_object(&application);
      u->get_root = NULL;
      u->get_toolkit_name = NULL;
      u->get_toolkit_version = NULL;
      g_type_class_unref(u);
      return 0;
    }
  }
  w->accessibility = new_node(w, 0, ATK_ROLE_FRAME, w->caption.title);
  w->accessible_nodes = g_hash_table_new(NULL, NULL);
  attach_node(application, w->accessibility);
  return 1;
}
int sw_access_begin(Window *w) {
  Access *frame = w->accessibility;
  if (!frame)
    return 0;
  if (strcmp(frame->base.name, w->caption.title))
    atk_object_set_name(ATK_OBJECT(frame), w->caption.title);
  frame->width = w->w;
  frame->height = w->h;
  frame->next = 0;
  g_hash_table_remove_all(w->accessible_nodes);
  return 1;
}
// Nodes arrive in preorder. Preserve object identity across ordinary repaints.
void sw_access_node(Window *w, unsigned id, unsigned parent, unsigned role,
                    unsigned tag, unsigned flags, int x, int y, int width,
                    int height, const char *name) {
  static const AtkRole roles[] = {
      ATK_ROLE_PANEL,        ATK_ROLE_PUSH_BUTTON,   ATK_ROLE_CHECK_BOX,
      ATK_ROLE_RADIO_BUTTON, ATK_ROLE_TOGGLE_BUTTON, ATK_ROLE_ENTRY,
      ATK_ROLE_SLIDER,       ATK_ROLE_PROGRESS_BAR,  ATK_ROLE_LIST,
      ATK_ROLE_LIST_ITEM,    ATK_ROLE_TABLE,         ATK_ROLE_TABLE_ROW,
      ATK_ROLE_TREE,         ATK_ROLE_PAGE_TAB,      ATK_ROLE_MENU,
      ATK_ROLE_MENU_ITEM,    ATK_ROLE_DIALOG,        ATK_ROLE_IMAGE,
      ATK_ROLE_LABEL,        ATK_ROLE_SCROLL_PANE,   ATK_ROLE_SEPARATOR};
  if (!w->accessibility || role >= G_N_ELEMENTS(roles) || !id)
    return;
  Access *p =
      g_hash_table_lookup(w->accessible_nodes, GUINT_TO_POINTER(parent));
  if (!p)
    p = w->accessibility;
  unsigned i = p->next++;
  Access *n = i < p->children->len ? p->children->pdata[i] : NULL;
  if (n && (n->id != id || n->tag != tag || n->base.role != roles[role])) {
    while (p->children->len > i)
      detach_node(p, p->children->len - 1);
    n = NULL;
  }
  bool fresh = n == NULL;
  if (fresh)
    n = new_node(w, id, roles[role], name);
  unsigned changed = n->flags ^ flags;
  n->next = 0;
  n->tag = tag;
  n->flags = flags;
  n->x = x;
  n->y = y;
  n->width = width;
  n->height = height;
  if (fresh)
    attach_node(p, n);
  else if (strcmp(n->base.name, name))
    atk_object_set_name(ATK_OBJECT(n), name);
  if (changed & FOCUSED)
    atk_object_notify_state_change(ATK_OBJECT(n), ATK_STATE_FOCUSED,
                                   !!(flags & FOCUSED));
  if (changed & CHECKED)
    atk_object_notify_state_change(ATK_OBJECT(n), ATK_STATE_CHECKED,
                                   !!(flags & CHECKED));
  if (changed & INACTIVE) {
    atk_object_notify_state_change(ATK_OBJECT(n), ATK_STATE_ENABLED,
                                   !(flags & INACTIVE));
    atk_object_notify_state_change(ATK_OBJECT(n), ATK_STATE_SENSITIVE,
                                   !(flags & INACTIVE));
  }
  g_hash_table_insert(w->accessible_nodes, GUINT_TO_POINTER(id), n);
}
static void trim_access(Access *n) {
  while (n->children->len > n->next)
    detach_node(n, n->children->len - 1);
  for (unsigned i = 0; i < n->next; i++)
    trim_access(n->children->pdata[i]);
}
void sw_access_end(Window *w) {
  if (w->accessibility)
    trim_access(w->accessibility);
}
