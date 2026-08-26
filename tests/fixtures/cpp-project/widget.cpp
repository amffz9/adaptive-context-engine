#include "widget.h"
#include <cstdio>

namespace ui {

int g_counter = 0;
static const char* kName = "widget";

Widget::Widget() : m_id(0) {}
Widget::Widget(WidgetId id) : m_id(id) {}
Widget::~Widget() {}

Widget* Widget::create(WidgetId id) { return new Widget(id); }

void Widget::draw(Renderer& r) const {
    helper(m_id);
    freeFunction(1, 2);
}

Widget& Widget::operator=(const Widget& other) { m_id = other.m_id; return *this; }
bool Widget::operator==(const Widget& other) const { return m_id == other.m_id; }

void Widget::Inner::tick() {}

template <typename T, int N>
T& FixedArray<T, N>::at(int i) { return data[i]; }

int freeFunction(int a, int b) { return a + b; }

} // namespace ui

void ui::detail::internalThing() {}

extern "C" int c_entry(int argc) { return argc; }

static void fileLocal() { ui::Widget w; w.draw(*(Renderer*)nullptr); }
