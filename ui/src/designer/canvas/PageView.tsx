// A whole template page as the print HTML lays it out (`.page`), without
// the flow rule: the designer shows declared boxes.

import { memo } from "react";

import type { PrintTemplate } from "../../api";
import { lookup, truthy } from "../state";
import { ElementView } from "./ElementView";
import { pageStyle } from "./style";

export interface PageViewProps {
  template: PrintTemplate;
  /** Height to draw; continuous pages pass a working length. */
  heightMm: number;
  /** Data the placeholders bind to; `undefined` shows them as typed. */
  data?: unknown;
}

/**
 * The page in CSS mm (scale it to zoom). The background underlay always
 * shows at its designer opacity; hidden elements are left out and elements
 * whose `visibleIf` fails for `data` are drawn faded.
 */
export const PageView = memo(function PageView({ template, heightMm, data }: PageViewProps) {
  const { page } = template;
  return (
    <div style={pageStyle(page.widthMm, heightMm)}>
      {page.background && (
        <img
          src={page.background.image}
          alt=""
          draggable={false}
          style={{
            position: "absolute",
            left: 0,
            top: 0,
            display: "block",
            width: "100%",
            height: "100%",
            maxWidth: "none",
            objectFit: "fill",
            opacity: page.background.opacity ?? 0.5,
          }}
        />
      )}
      {template.elements.map((element) =>
        element.hidden === true ? null : (
          <ElementView
            key={element.id}
            element={element}
            data={data}
            faded={
              data !== undefined &&
              element.visibleIf !== undefined &&
              element.visibleIf !== "" &&
              !truthy(lookup(data, element.visibleIf))
            }
          />
        ),
      )}
    </div>
  );
});
