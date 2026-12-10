# Interactive WASM Playground

Launch the zero-server **placekit WASM Playground**:

[Open Interactive WASM Playground](./playground/index.html)

Everything runs locally inside browser memory using `placekit-wasm` (`placekit-core` compiled with `--no-default-features` for `wasm32-unknown-unknown`), with zero backend servers and zero API keys required.

## Things to Try

1. **Search vs. Details SKU Trap:** Set Endpoint to **Auto-infer from paths** and type `places.formattedAddress` (`pro`) vs. `formattedAddress` (`essentials`) to watch how Google Places API (New) prices identical field names differently depending on the endpoint.
2. **Tier Escalation Debugging:** Click **Details Pro**, then add `,reviews` to the mask to see the triggered tier jump immediately from `pro` to `enterprise_atmosphere` and see `reviews` highlighted as the exact driver.
3. **UK Contested Cities (`GB`):** Load the London preset in the Global Address Normalizer to inspect how `placekit.address` surfaces `Westminster` (`locality`) vs. `London` (`postal_town`) as `contested` instead of silently picking one.
4. **UAE Postal Fallback (`AE`):** Load the Dubai preset to observe automatic fallback from missing `addressComponents` locality to `postalAddress.locality`.
