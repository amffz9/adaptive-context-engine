#pragma once
#include <vector>
#include "base.h"

#define MAX_WIDGETS 64
#define WIDGET_API __declspec(dllexport)

class Renderer;            // forward decl
struct Point;              // forward decl

typedef unsigned int WidgetId;
using WidgetList = std::vector<int>;

enum Color { Red, Green, Blue };
enum class Mode : int { Off = 0, On = 1 };

namespace ui {

/// A widget in the UI tree.
class Widget : public Base {
public:
    Widget();
    explicit Widget(WidgetId id);
    virtual ~Widget();

    static const int kDefaultSize = 10;
    static Widget* create(WidgetId id);

    void draw(Renderer& r) const;
    const std::string& name() const { return m_name; }
    Widget& operator=(const Widget& other);
    bool operator==(const Widget& other) const;

    struct Bounds { int x, y, w, h; };
    class Inner { public: void tick(); };

    template <typename T>
    T convert(const T& v) const { return v; }

private:
    WidgetId m_id;
    std::string m_name;
    Bounds m_bounds;
    void (*m_callback)(int);
};

template <typename T, int N>
class FixedArray {
public:
    T& at(int i);
    T data[N];
};

inline int helper(int x) { return x * 2; }
int freeFunction(int a, int b);
extern int g_counter;

} // namespace ui

namespace ui::detail {
    void internalThing();
}

extern "C" {
    WIDGET_API int c_entry(int argc);
}
