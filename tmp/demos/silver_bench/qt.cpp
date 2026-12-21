// Copyright (c) 2026 Finlifin
// SPDX-License-Identifier: MPL-2.0

#include "common.h"
#include <QGuiApplication>
#include <QPainter>
#include <QQuickItem>
#include <QQuickWindow>
#include <QSGTextNode>
#include <QTextLayout>
#include <QTimer>
static QFont font16() {
  QFont f("DejaVu Sans");
  f.setPixelSize(16);
  return f;
}
static void layout(QTextLayout &l, int width) {
  l.beginLayout();
  for (;;) {
    auto line = l.createLine();
    if (!line.isValid())
      break;
    line.setLineWidth(width ? width : 100000);
  }
  l.endLayout();
}
static void cpu() {
  auto f = font16();
  for (auto c : cases) {
    f.setFamily(strcmp(c.name, "cjk") == 0 ? "YRDZST" : "DejaVu Sans");
    QString text = QString::fromUtf8(c.text);
    for (int j = 0; j < 55; j++) {
      int total = 0;
      auto t = Clock::now();
      for (int i = 0; i < 256; i++) {
        QTextLayout l(text, f);
        layout(l, c.width);
        int width = 0;
        for (int k = 0; k < l.lineCount(); k++)
          width = std::max(width, int(l.lineAt(k).naturalTextWidth()));
        total += width + 1000 * l.lineCount();
      }
      report(c.name, ns(t), 256, total);
    }
  }
  QImage image(1200, 800, QImage::Format_ARGB32_Premultiplied);
  std::array<QTextLayout, 128> lines;
  for (auto &l : lines) {
    l.setFont(f);
    l.setText(cases[0].text);
    l.setCacheEnabled(true);
    layout(l, 0);
  }
  for (int j = 0; j < 105; j++) {
    auto t = Clock::now();
    image.fill(QColor(24, 28, 30));
    QPainter p(&image);
    p.setPen(QColor(228, 229, 223));
    for (int i = 0; i < 128; i++)
      lines[i].draw(&p, QPointF(i % 4 * 300 + 12 + j % 32,
                                i / 4 * 25 + 18 - lines[i].lineAt(0).ascent()));
    p.end();
    auto elapsed = ns(t);
    report("raster", elapsed, 1, qRed(image.pixel(0, 0)));
  }
}
struct Grid : QQuickItem {
  Grid(QQuickItem *parent) : QQuickItem(parent) {
    setSize({1200, 800});
    setFlag(ItemHasContents);
  }
  QSGNode *updatePaintNode(QSGNode *old, UpdatePaintNodeData *) override {
    if (old)
      return old;
    if (window()->rendererInterface()->graphicsApi() !=
        QSGRendererInterface::Vulkan)
      qFatal("Vulkan required");
    fprintf(stderr, "renderer Qt Quick Vulkan\n");
    auto node = window()->createTextNode();
    node->setColor(QColor(228, 229, 223));
    QTextLayout l(cases[0].text, font16());
    l.setCacheEnabled(true);
    layout(l, 0);
    for (int i = 0; i < 128; i++)
      node->addTextLayout(
          QPointF(i % 4 * 300 + 12, i / 4 * 25 + 18 - l.lineAt(0).ascent()),
          &l);
    return node;
  }
};
int main(int argc, char **argv) {
  QGuiApplication a(argc, argv);
  if (argc == 1) {
    cpu();
    return 0;
  }
  QQuickWindow::setGraphicsApi(QSGRendererInterface::Vulkan);
  QQuickWindow w;
  w.setFlags(Qt::FramelessWindowHint);
  w.resize(1200, 800);
  w.setColor(QColor(24, 28, 30));
  Grid grid(w.contentItem());
  grid.setX(1);
  auto start = Clock::now();
  int frame = 0;
  QObject::connect(
      &w, &QQuickWindow::frameSwapped, &w,
      [&] {
        report("frame", ns(start), frame, 0);
        if (++frame == 1200)
          a.quit();
        else
          grid.setX(offset(frame + 1));
      },
      Qt::QueuedConnection);
  w.show();
  return a.exec();
}
