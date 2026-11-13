package com.example;

import java.util.List;
import java.util.*;
import static java.lang.Math.PI;

/**
 * A widget in the UI tree.
 */
public class Widget implements Drawable {
    public static final int MAX_SIZE = 100;
    private String name;

    public Widget(String name) {
        this.name = name;
    }

    public void draw() {
        System.out.println(name);
    }

    public String getName() {
        return name;
    }

    static class Inner {
        void tick() {}
    }
}

interface Drawable {
    int DEFAULT_SIZE = 10;

    void draw();

    default void reset() {
        // no-op
    }
}

enum Color {
    RED, GREEN, BLUE;

    static Color fromName(String name) {
        return valueOf(name);
    }
}

record Point(int x, int y) {
    Point {
        if (x < 0) {
            throw new IllegalArgumentException();
        }
    }
}
